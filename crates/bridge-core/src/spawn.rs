//! Agent tab/pane spawning. Port of `src/spawn/*`.
//!
//! `build_agent_command` is the single source of truth for the command line
//! that launches a new agent: fed to a multiplexer to spawn a tab, or
//! printed for the human to run when we cannot spawn programmatically.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentTool {
    Pi,
    Claude,
}

impl AgentTool {
    pub fn as_str(&self) -> &'static str {
        match self {
            AgentTool::Pi => "pi",
            AgentTool::Claude => "claude",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnRequest {
    pub tool: AgentTool,
    /// Memorable handle the new agent claims via set_name.
    pub name: String,
    /// What the new agent should do.
    pub task: String,
    /// Who to report back to — the requester's agentId or set_name handle.
    pub requester: String,
    /// Optional human-readable requester name, used only in the prose.
    pub requester_display: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCommand {
    /// Executable + args, ready for execFile-style spawning.
    pub argv: Vec<String>,
    /// Same command as a single copy-pasteable shell string.
    pub shell: String,
    /// The startup prompt embedded in argv — always a single line.
    pub prompt: String,
    /// The agent's handle, reused as the tab/window title by the spawner.
    pub label: String,
}

/// The startup prompt MUST be a single line: it gets typed into a terminal
/// via `send` / `send-keys`, and any embedded newline would fire Enter
/// mid-command and run a partial line.
pub fn build_startup_prompt(req: &SpawnRequest) -> String {
    let report_to = req
        .requester_display
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|display| format!("{display} (agent:{})", req.requester))
        .unwrap_or_else(|| format!("agent:{}", req.requester));
    format!(
        "You are joining a shared agent bridge as \"{name}\". Get online first: (1) activate bridge comms using the agent-bridge skill / bridge tool; (2) claim your handle by calling set_name \"{name}\"; (3) DM {report_to} to confirm you are active — send to=\"agent:{requester}\" message=\"{name} online, ready\". Then do this task and report progress and the final result back to {report_to} over the bridge: {task}",
        name = req.name,
        report_to = report_to,
        requester = req.requester,
        task = req.task,
    )
}

/// POSIX single-quote escaping: wrap in '...', and turn each ' into '\''
/// so the whole thing survives being pasted into a shell verbatim.
pub fn sh_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

pub fn build_agent_command(req: &SpawnRequest) -> AgentCommand {
    let prompt = build_startup_prompt(req);
    let argv = vec![req.tool.as_str().to_string(), prompt.clone()];
    let shell = format!(
        "{} {}",
        argv[0],
        argv[1..].iter().map(|arg| sh_single_quote(arg)).collect::<Vec<_>>().join(" ")
    );
    AgentCommand {
        argv,
        shell,
        prompt,
        label: req.name.clone(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentBackend {
    Cmux,
    Tmux,
    Zellij,
    Emulator,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnMethod {
    CmuxCli,
    TmuxCli,
    ZellijCli,
    Manual,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnCapability {
    pub backend: AgentBackend,
    /// True only when we can open a tab/pane without human intervention.
    pub can_spawn_tab: bool,
    /// Strategy id the spawner dispatches on. `Manual` = print the command.
    pub method: SpawnMethod,
    /// Human-readable explanation — always populated, including on fallback.
    pub detail: String,
}

/// Detection MUST go pane-controller -> emulator (specific -> generic), never
/// the reverse. Critical case: cmux is layered ON TOP of ghostty, so the
/// same env exposes both `TERM_PROGRAM=ghostty` and `CMUX_SOCKET_PATH`.
/// Checking the emulator first would wrongly report "cannot spawn a tab"
/// while the cmux CLI+socket are right there. Port of `probeSpawnCapability`.
pub fn probe_spawn_capability(env: &dyn Fn(&str) -> Option<String>) -> SpawnCapability {
    if let Some(socket) = env("CMUX_SOCKET_PATH") {
        let bin = env("CMUX_BUNDLED_CLI_PATH").unwrap_or_else(|| "cmux".to_string());
        return SpawnCapability {
            backend: AgentBackend::Cmux,
            can_spawn_tab: true,
            method: SpawnMethod::CmuxCli,
            detail: format!("cmux via {bin} (socket {socket})"),
        };
    }
    if env("TMUX").is_some() {
        return SpawnCapability {
            backend: AgentBackend::Tmux,
            can_spawn_tab: true,
            method: SpawnMethod::TmuxCli,
            detail: "tmux via `new-window` + `send-keys`".to_string(),
        };
    }
    if env("ZELLIJ").is_some() {
        return SpawnCapability {
            backend: AgentBackend::Zellij,
            can_spawn_tab: true,
            method: SpawnMethod::ZellijCli,
            detail: "zellij via `zellij action new-pane`".to_string(),
        };
    }
    let emu = env("TERM_PROGRAM")
        .or_else(|| env("TERM"))
        .unwrap_or_else(|| "unknown".to_string());
    SpawnCapability {
        backend: AgentBackend::Emulator,
        can_spawn_tab: false,
        method: SpawnMethod::Manual,
        detail: format!("no pane controller detected (emulator: {emu}) — cannot open a tab programmatically"),
    }
}

pub fn probe_spawn_capability_from_process_env() -> SpawnCapability {
    probe_spawn_capability(&|key| std::env::var(key).ok())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnResult {
    /// True when we opened a tab/pane programmatically; false means the
    /// human must run it.
    pub spawned: bool,
    pub backend: AgentBackend,
    pub detail: String,
    /// Present when `spawned` is false — the exact command for the human.
    pub manual_command: Option<String>,
}

/// A runner is injectable so tests never touch a real terminal. It mirrors
/// `execFileSync`: takes an executable + args and returns stdout.
pub type Runner<'a> = dyn Fn(&str, &[String]) -> Result<String, String> + 'a;

fn default_runner(file: &str, args: &[String]) -> Result<String, String> {
    let output = std::process::Command::new(file)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "{file} exited with {}",
            output.status.code().map(|c| c.to_string()).unwrap_or_else(|| "signal".to_string())
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Open a new tab/pane running `cmd`, using whatever the current terminal
/// supports. Always returns a result — on any failure or an unsupported
/// host it degrades to the manual command instead of throwing.
/// Port of `spawnAgentTab`.
pub fn spawn_agent_tab(
    cmd: &AgentCommand,
    cap: &SpawnCapability,
    env: &dyn Fn(&str) -> Option<String>,
    run: &Runner<'_>,
) -> SpawnResult {
    let manual = |detail: String| SpawnResult {
        spawned: false,
        backend: cap.backend,
        detail,
        manual_command: Some(cmd.shell.clone()),
    };

    if !cap.can_spawn_tab {
        return manual(format!("{} — run this command in a new tab yourself", cap.detail));
    }

    let result = match cap.backend {
        AgentBackend::Cmux => {
            let bin = env("CMUX_BUNDLED_CLI_PATH").unwrap_or_else(|| "cmux".to_string());
            match run(
                &bin,
                &[
                    "new-pane".into(),
                    "--type".into(),
                    "terminal".into(),
                    "--direction".into(),
                    "down".into(),
                    "--focus".into(),
                    "true".into(),
                ],
            ) {
                Ok(out) => {
                    // Mirrors the TS `/surface:\d+/` match on the raw output.
                    let ref_ = out.split_whitespace().find_map(|word| {
                        let start = word.find("surface:")?;
                        let digits: String = word[start + 8..].chars().take_while(|c| c.is_ascii_digit()).collect();
                        if digits.is_empty() {
                            None
                        } else {
                            Some(format!("surface:{digits}"))
                        }
                    });
                    match ref_ {
                        Some(r) => {
                            let surface = r.to_string();
                            let sent = run(&bin, &["send".into(), "--surface".into(), surface.clone(), cmd.shell.clone()])
                                .and_then(|_| run(&bin, &["send-key".into(), "--surface".into(), surface.clone(), "Enter".into()]));
                            match sent {
                                Ok(_) => Ok(SpawnResult {
                                    spawned: true,
                                    backend: AgentBackend::Cmux,
                                    detail: format!("opened cmux pane {surface} running \"{}\"", cmd.label),
                                    manual_command: None,
                                }),
                                Err(e) => Err(format!("cmux send failed: {e}")),
                            }
                        }
                        None => Err(format!("cmux new-pane returned no surface ref ({}) — run it yourself", out.trim())),
                    }
                }
                Err(e) => Err(e),
            }
        }
        AgentBackend::Tmux => match run("tmux", &["new-window".into(), "-n".into(), cmd.label.clone(), cmd.shell.clone()]) {
            Ok(_) => Ok(SpawnResult {
                spawned: true,
                backend: AgentBackend::Tmux,
                detail: format!("opened tmux window \"{}\"", cmd.label),
                manual_command: None,
            }),
            Err(e) => Err(e),
        },
        AgentBackend::Zellij => {
            let mut args = vec!["run".to_string(), "--name".to_string(), cmd.label.clone(), "--".to_string()];
            args.extend(cmd.argv.iter().cloned());
            match run("zellij", &args) {
                Ok(_) => Ok(SpawnResult {
                    spawned: true,
                    backend: AgentBackend::Zellij,
                    detail: format!("opened zellij pane \"{}\"", cmd.label),
                    manual_command: None,
                }),
                Err(e) => Err(e),
            }
        }
        AgentBackend::Emulator => {
            return manual(format!("{} — run this command yourself", cap.detail));
        }
    };

    match result {
        Ok(r) => r,
        Err(msg) => manual(format!("could not spawn a tab ({msg}) — run this command yourself")),
    }
}

pub fn spawn_agent_tab_default(cmd: &AgentCommand) -> SpawnResult {
    let env = |key: &str| std::env::var(key).ok();
    let cap = probe_spawn_capability(&env);
    spawn_agent_tab(cmd, &cap, &env, &default_runner)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req() -> SpawnRequest {
        SpawnRequest {
            tool: AgentTool::Pi,
            name: "test-verifier".into(),
            task: "verify the PR".into(),
            requester: "claude-code-42".into(),
            requester_display: Some("Claude".into()),
        }
    }

    #[test]
    fn startup_prompt_is_single_line_and_addresses_requester() {
        let prompt = build_startup_prompt(&req());
        assert!(!prompt.contains('\n'));
        assert!(prompt.contains("\"test-verifier\""));
        assert!(prompt.contains("Claude (agent:claude-code-42)"));
        assert!(prompt.contains("verify the PR"));
    }

    #[test]
    fn startup_prompt_without_display_uses_agent_id_only() {
        let mut r = req();
        r.requester_display = None;
        let prompt = build_startup_prompt(&r);
        assert!(prompt.contains("DM agent:claude-code-42"));
    }

    #[test]
    fn sh_single_quote_escapes_embedded_quotes() {
        assert_eq!(sh_single_quote("plain"), "'plain'");
        assert_eq!(sh_single_quote("it's"), "'it'\\''s'");
    }

    #[test]
    fn build_agent_command_uses_tool_argv_and_quoted_shell() {
        let cmd = build_agent_command(&req());
        assert_eq!(cmd.argv[0], "pi");
        assert_eq!(cmd.argv[1], cmd.prompt);
        assert!(cmd.shell.starts_with("pi '"));
        assert_eq!(cmd.label, "test-verifier");
    }

    #[test]
    fn probe_prefers_cmux_over_ghostty() {
        let env = |key: &str| -> Option<String> {
            match key {
                "CMUX_SOCKET_PATH" => Some("/tmp/cmux.sock".into()),
                "TERM_PROGRAM" => Some("ghostty".into()),
                _ => None,
            }
        };
        let cap = probe_spawn_capability(&env);
        assert_eq!(cap.backend, AgentBackend::Cmux);
        assert!(cap.can_spawn_tab);
        assert_eq!(cap.method, SpawnMethod::CmuxCli);
    }

    #[test]
    fn probe_falls_back_to_emulator_manual() {
        let env = |key: &str| -> Option<String> {
            match key {
                "TERM_PROGRAM" => Some("ghostty".into()),
                _ => None,
            }
        };
        let cap = probe_spawn_capability(&env);
        assert_eq!(cap.backend, AgentBackend::Emulator);
        assert!(!cap.can_spawn_tab);
        assert_eq!(cap.method, SpawnMethod::Manual);
    }

    #[test]
    fn probe_detects_tmux_and_zellij() {
        let tmux = |key: &str| -> Option<String> {
            match key { "TMUX" => Some("/tmp/tmux".into()), _ => None }
        };
        assert_eq!(probe_spawn_capability(&tmux).backend, AgentBackend::Tmux);
        let zellij = |key: &str| -> Option<String> {
            match key { "ZELLIJ" => Some("0".into()), _ => None }
        };
        assert_eq!(probe_spawn_capability(&zellij).backend, AgentBackend::Zellij);
    }

    #[test]
    fn spawn_degrades_to_manual_when_cannot_spawn() {
        let cmd = build_agent_command(&req());
        let env = |_: &str| None;
        let cap = probe_spawn_capability(&env);
        let result = spawn_agent_tab(&cmd, &cap, &env, &|_, _| Ok(String::new()));
        assert!(!result.spawned);
        assert_eq!(result.manual_command.as_deref(), Some(cmd.shell.as_str()));
    }

    #[test]
    fn spawn_tmux_uses_new_window_with_shell() {
        let cmd = build_agent_command(&req());
        let calls = std::sync::Mutex::new(Vec::new());
        let env = |key: &str| -> Option<String> {
            match key { "TMUX" => Some("/tmp/tmux".into()), _ => None }
        };
        let cap = probe_spawn_capability(&env);
        let runner = |file: &str, args: &[String]| -> Result<String, String> {
            calls.lock().unwrap().push((file.to_string(), args.to_vec()));
            Ok(String::new())
        };
        let result = spawn_agent_tab(&cmd, &cap, &env, &runner);
        assert!(result.spawned);
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "tmux");
        assert_eq!(calls[0].1[0], "new-window");
        assert_eq!(calls[0].1[2], cmd.label);
        assert_eq!(calls[0].1[3], cmd.shell);
    }

    #[test]
    fn spawn_cmux_two_step_send_and_enter() {
        let cmd = build_agent_command(&req());
        let calls = std::sync::Mutex::new(Vec::new());
        let env = |key: &str| -> Option<String> {
            match key {
                "CMUX_SOCKET_PATH" => Some("/tmp/cmux.sock".into()),
                _ => None,
            }
        };
        let cap = probe_spawn_capability(&env);
        let runner = |file: &str, args: &[String]| -> Result<String, String> {
            calls.lock().unwrap().push((file.to_string(), args.to_vec()));
            if args.first().map(String::as_str) == Some("new-pane") {
                return Ok("created surface:42\n".to_string());
            }
            Ok(String::new())
        };
        let result = spawn_agent_tab(&cmd, &cap, &env, &runner);
        assert!(result.spawned, "{:?}", result);
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert!(calls[1].1.contains(&"surface:42".to_string()));
        assert_eq!(calls[2].1.last().map(String::as_str), Some("Enter"));
    }

    #[test]
    fn spawn_cmux_without_surface_ref_degrades_to_manual() {
        let cmd = build_agent_command(&req());
        let env = |key: &str| -> Option<String> {
            match key { "CMUX_SOCKET_PATH" => Some("/tmp/s".into()), _ => None }
        };
        let cap = probe_spawn_capability(&env);
        let result = spawn_agent_tab(&cmd, &cap, &env, &|_, _| Ok("no ref here".to_string()));
        assert!(!result.spawned);
        assert_eq!(result.manual_command.as_deref(), Some(cmd.shell.as_str()));
    }

    #[test]
    fn spawn_runner_failure_degrades_to_manual() {
        let cmd = build_agent_command(&req());
        let env = |key: &str| -> Option<String> {
            match key { "TMUX" => Some("/tmp/tmux".into()), _ => None }
        };
        let cap = probe_spawn_capability(&env);
        let result = spawn_agent_tab(&cmd, &cap, &env, &|_, _| Err("boom".to_string()));
        assert!(!result.spawned);
        assert!(result.detail.contains("boom"));
    }
}
