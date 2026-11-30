//! The coding agents that can write summaries (Claude Code and pi), the
//! models and effort levels each offers, and the picks you made last time.
//!
//! Claude Code takes model aliases (`fable`, `opus`, …) that always mean the
//! latest model, so its list is fixed. pi lists what it can reach with
//! `pi --list-models`; that takes several seconds, so the list is cached in
//! `pi-models.json` and refreshed in the background at launch.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{anyhow, Context as _};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{self, Config};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    #[default]
    Claude,
    Codex,
    Pi,
}

impl Agent {
    pub const ALL: [Agent; 3] = [Agent::Claude, Agent::Codex, Agent::Pi];

    pub fn label(self) -> &'static str {
        match self {
            Agent::Claude => "Claude Code",
            Agent::Codex => "Codex",
            Agent::Pi => "pi",
        }
    }

    fn program(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
            Agent::Pi => "pi",
        }
    }

    pub fn parse(name: &str) -> Option<Agent> {
        match name {
            "claude" | "claude-code" => Some(Agent::Claude),
            "codex" => Some(Agent::Codex),
            "pi" => Some(Agent::Pi),
            _ => None,
        }
    }

    /// Values for `--effort` (Claude Code) or `--thinking` (pi).
    pub fn effort_levels(self) -> &'static [&'static str] {
        match self {
            Agent::Claude => &["low", "medium", "high", "xhigh", "max"],
            Agent::Codex => &["low", "medium", "high", "xhigh", "max", "ultra"],
            Agent::Pi => &["off", "minimal", "low", "medium", "high", "xhigh", "max"],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelOption {
    /// Passed to `--model`. Empty means the agent's own default.
    pub id: String,
    pub label: String,
    /// Menu group: "Claude Code", or the pi provider.
    pub group: String,
    /// The model takes an effort / thinking level.
    pub effort: bool,
    /// The provider's login looked broken when the list was loaded.
    #[serde(default)]
    pub needs_login: bool,
    /// Effort levels this model takes, when it lists its own (Codex).
    /// Empty: the agent's usual levels.
    #[serde(default)]
    pub efforts: Vec<String>,
}

/// What the agent uses when we pass neither `--model` nor an effort.
#[derive(Clone, Debug, Default)]
pub struct Defaults {
    pub model: String,
    pub effort: String,
}

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// `model` and `effortLevel` from `~/.claude/settings.json`.
pub fn claude_defaults() -> Defaults {
    let settings = read_json(&home().join(r".claude\settings.json")).unwrap_or_default();
    Defaults {
        model: settings["model"].as_str().unwrap_or("").to_string(),
        effort: settings["effortLevel"].as_str().unwrap_or("").to_string(),
    }
}

fn codex_home() -> PathBuf {
    std::env::var_os("CODEX_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".codex"))
}

/// `model` and `model_reasoning_effort` from `~/.codex/config.toml`.
pub fn codex_defaults() -> Defaults {
    let config: toml::Table = std::fs::read_to_string(codex_home().join("config.toml"))
        .ok()
        .and_then(|text| text.parse().ok())
        .unwrap_or_default();
    let get = |key: &str| config.get(key).and_then(|v| v.as_str()).unwrap_or("").to_string();
    Defaults { model: get("model"), effort: get("model_reasoning_effort") }
}

/// The default entry, then the models Codex lists in its picker
/// (`~/.codex/models_cache.json`, refreshed by Codex itself), each with the
/// effort levels it supports.
pub fn codex_models(defaults: &Defaults) -> Vec<ModelOption> {
    let cache = read_json(&codex_home().join("models_cache.json")).unwrap_or_default();
    let mut listed: Vec<(i64, ModelOption)> = cache["models"]
        .as_array()
        .map(|models| {
            models
                .iter()
                .filter(|m| m["visibility"] == "list")
                .filter_map(|m| {
                    let slug = m["slug"].as_str()?;
                    let efforts: Vec<String> = m["supported_reasoning_levels"]
                        .as_array()
                        .map(|levels| levels.iter().filter_map(|l| l["effort"].as_str().map(str::to_string)).collect())
                        .unwrap_or_default();
                    Some((
                        m["priority"].as_i64().unwrap_or(i64::MAX),
                        ModelOption {
                            id: slug.to_string(),
                            label: m["display_name"].as_str().unwrap_or(slug).to_string(),
                            group: "Codex".into(),
                            effort: !efforts.is_empty(),
                            needs_login: false,
                            efforts,
                        },
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    listed.sort_by_key(|(priority, _)| *priority);
    let mut default = default_option(Agent::Codex, defaults);
    if let Some((_, model)) = listed.iter().find(|(_, m)| m.id == defaults.model) {
        default.efforts = model.efforts.clone();
    }
    std::iter::once(default).chain(listed.into_iter().map(|(_, m)| m)).collect()
}

fn pi_agent_dir() -> PathBuf {
    std::env::var_os("PI_CODING_AGENT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(r".pi\agent"))
}

/// `defaultProvider/defaultModel` and `defaultThinkingLevel` from pi's settings.
pub fn pi_defaults() -> Defaults {
    let settings = read_json(&pi_agent_dir().join("settings.json")).unwrap_or_default();
    let provider = settings["defaultProvider"].as_str().unwrap_or("");
    let model = settings["defaultModel"].as_str().unwrap_or("");
    Defaults {
        model: match (provider.is_empty(), model.is_empty()) {
            (false, false) => format!("{provider}/{model}"),
            (_, false) => model.to_string(),
            _ => String::new(),
        },
        effort: settings["defaultThinkingLevel"].as_str().unwrap_or("").to_string(),
    }
}

fn default_option(agent: Agent, defaults: &Defaults) -> ModelOption {
    let label = if defaults.model.is_empty() {
        format!("{} の既定", agent.label())
    } else {
        format!("既定（{}）", defaults.model)
    };
    ModelOption { id: String::new(), label, group: "既定".into(), effort: true, needs_login: false, efforts: Vec::new() }
}

pub fn claude_models(defaults: &Defaults) -> Vec<ModelOption> {
    let mut models = vec![default_option(Agent::Claude, defaults)];
    for (id, label) in [("fable", "Fable"), ("opus", "Opus"), ("sonnet", "Sonnet"), ("haiku", "Haiku")] {
        models.push(ModelOption {
            id: id.into(),
            label: format!("{label}（最新）"),
            group: "Claude Code".into(),
            effort: true,
            needs_login: false,
            efforts: Vec::new(),
        });
    }
    models
}

/// The default entry followed by pi's models, `provider/model` each.
pub fn pi_models(defaults: &Defaults, listed: &[ModelOption]) -> Vec<ModelOption> {
    let mut default = default_option(Agent::Pi, defaults);
    if let Some(model) = listed.iter().find(|m| m.id == defaults.model) {
        default.effort = model.effort;
        default.needs_login = model.needs_login;
    }
    std::iter::once(default).chain(listed.iter().cloned()).collect()
}

fn cache_path() -> PathBuf {
    config::data_dir().join("pi-models.json")
}

/// The list saved by the last successful [`load_pi_models`].
pub fn cached_pi_models() -> Vec<ModelOption> {
    std::fs::read_to_string(cache_path())
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Runs `pi --list-models` (and a quick login check per provider) and
/// caches the result. Blocking: call from a background task.
pub fn load_pi_models(config: &Config) -> anyhow::Result<Vec<ModelOption>> {
    let pi = program(Agent::Pi, config)?;
    let mut command = Command::new(&pi);
    command
        .args(["--list-models", "--offline"])
        .current_dir(config::data_dir())
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    no_window(&mut command);
    let output = command.output().with_context(|| format!("pi を起動できません: {}", pi.display()))?;
    let mut models = parse_list_models(&String::from_utf8_lossy(&output.stdout));
    if models.is_empty() {
        return Err(anyhow!("pi --list-models がモデルを返しませんでした（{}）", output.status));
    }

    let mut providers: Vec<String> = models.iter().map(|m| m.group.clone()).collect();
    providers.dedup();
    for provider in providers {
        if provider_login_invalid(&pi, &provider) {
            for model in models.iter_mut().filter(|m| m.group == provider) {
                model.needs_login = true;
            }
        }
    }
    if let Ok(text) = serde_json::to_string(&models) {
        std::fs::create_dir_all(config::data_dir()).ok();
        let _ = std::fs::write(cache_path(), text);
    }
    Ok(models)
}

/// `pi auth check` says `ready` for some broken logins and `not_ready` for
/// providers that work through another CLI, so only a flat `invalid` counts.
fn provider_login_invalid(pi: &Path, provider: &str) -> bool {
    let mut command = Command::new(pi);
    command
        .args(["auth", "check", "--provider", provider, "--json"])
        .current_dir(config::data_dir())
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    no_window(&mut command);
    let Ok(output) = command.output() else { return false };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .any(|v| v["status"] == "invalid")
}

/// `provider  model  context  max-out  thinking  images` rows.
fn parse_list_models(text: &str) -> Vec<ModelOption> {
    text.lines()
        .filter_map(|line| {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 5 || cols[0] == "provider" || cols[0].starts_with('[') {
                return None;
            }
            Some(ModelOption {
                id: format!("{}/{}", cols[0], cols[1]),
                label: cols[1].to_string(),
                group: cols[0].to_string(),
                effort: cols[4] == "yes",
                needs_login: false,
            efforts: Vec::new(),
            })
        })
        .collect()
}

/// Model and effort picked for one agent. Empty means "the agent's default".
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Choice {
    pub model: String,
    pub effort: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct UiState {
    pub summary_agent: Agent,
    pub claude: Choice,
    pub codex: Choice,
    pub pi: Choice,
    /// whisper language for the PC audio, picked in the window (`ja`, `en`,
    /// `auto`). Empty: config.
    pub language_them: String,
    /// whisper language for your microphone. Empty: config.
    pub language_me: String,
    /// 日本語訳 of English lines while recording.
    pub translate: bool,
    /// Screenshots of the app playing sound while recording.
    pub screenshots: bool,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            summary_agent: Agent::default(),
            claude: Choice::default(),
            codex: Choice::default(),
            pi: Choice::default(),
            language_them: String::new(),
            language_me: String::new(),
            translate: true,
            screenshots: true,
        }
    }
}

impl UiState {
    pub fn choice(&self, agent: Agent) -> &Choice {
        match agent {
            Agent::Claude => &self.claude,
            Agent::Codex => &self.codex,
            Agent::Pi => &self.pi,
        }
    }

    pub fn choice_mut(&mut self, agent: Agent) -> &mut Choice {
        match agent {
            Agent::Claude => &mut self.claude,
            Agent::Codex => &mut self.codex,
            Agent::Pi => &mut self.pi,
        }
    }
}

fn state_path() -> PathBuf {
    config::data_dir().join("ui-state.json")
}

pub fn load_state() -> UiState {
    std::fs::read_to_string(state_path())
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

pub fn save_state(state: &UiState) {
    if let Ok(text) = serde_json::to_string_pretty(state) {
        std::fs::create_dir_all(config::data_dir()).ok();
        let _ = std::fs::write(state_path(), text);
    }
}

/// The configured path, else the first `claude`/`pi` on PATH, else where the
/// installers put them (an app started from Explorer can miss a fresh PATH).
pub fn program(agent: Agent, config: &Config) -> anyhow::Result<PathBuf> {
    let configured = match agent {
        Agent::Claude => &config.claude_cli,
        Agent::Codex => &config.codex_cli,
        Agent::Pi => &config.pi_cli,
    };
    if !configured.as_os_str().is_empty() {
        return if configured.is_file() {
            Ok(configured.clone())
        } else {
            Err(anyhow!("{} が見つかりません: {}", agent.label(), configured.display()))
        };
    }
    let name = agent.program();
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    dirs.push(home().join(r".local\bin"));
    if let Some(appdata) = std::env::var_os("APPDATA") {
        dirs.push(PathBuf::from(appdata).join("npm"));
    }
    for dir in dirs {
        for ext in ["exe", "cmd", "bat"] {
            let candidate = dir.join(format!("{name}.{ext}"));
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    Err(anyhow!(
        "{} が見つかりません。インストールするか、設定の {name}_cli にパスを書いてください。",
        agent.label()
    ))
}

pub fn no_window(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pi_model_table() {
        let text = "\
provider      model                         context  max-out  thinking  images
anthropic     claude-haiku-5-5              1M       128K     yes       yes
deepseek      deepseek-chat                 128K     8K       no        no
";
        let models = parse_list_models(text);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "anthropic/claude-haiku-5-5");
        assert_eq!(models[0].group, "anthropic");
        assert!(models[0].effort);
        assert!(!models[1].effort);
    }

    #[test]
    fn pi_default_takes_the_listed_models_traits() {
        let defaults = Defaults { model: "deepseek/deepseek-chat".into(), effort: String::new() };
        let listed = parse_list_models("deepseek deepseek-chat 128K 8K no no\n");
        let models = pi_models(&defaults, &listed);
        assert_eq!(models[0].id, "");
        assert!(!models[0].effort);
        assert_eq!(models.len(), 2);
    }
}
