//! `bridge-harness-setup` — registers the MCP server, the rewake Stop hook,
//! and the agent-bridge skill in Claude Code's config. Safe to re-run: it
//! also moves registrations left by the TypeScript releases to these binaries.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

use bridge_core::claude_config::{read_json, register_hook, register_mcp, write_json, Outcome};
use bridge_core::config::{
    check_nats_running, detect_nats_installed, get_nats_install_instructions, start_nats_server,
    which,
};
use bridge_core::rewake_hook::claude_settings_path;
use bridge_core::skill::{install_skill, SkillOutcome};
use serde_json::Value;

fn success(msg: &str) {
    println!("  ✓ {msg}");
}

fn warn(msg: &str) {
    println!("  ⚠ {msg}");
}

fn error(msg: &str) {
    println!("  ✗ {msg}");
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

/// The MCP server and hook binaries are installed next to this one.
fn sibling(name: &str) -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| format!("cannot locate this executable: {e}"))?;
    let path = exe.with_file_name(name);
    if !path.is_file() {
        return Err(format!("{} not found — reinstall bridge-harness", path.display()));
    }
    Ok(path.to_string_lossy().into_owned())
}

fn register(
    what: &str,
    path: &Path,
    binary: &str,
    apply: fn(&mut Value, &str) -> Result<Outcome, String>,
) -> Result<(), String> {
    let binary = sibling(binary)?;
    let mut config = read_json(path)?;
    let outcome = apply(&mut config, &binary).map_err(|e| format!("{}: {e}", path.display()))?;
    if outcome.changed() {
        write_json(path, &config)?;
    }
    match outcome {
        Outcome::Added => success(&format!("{what} registered in {}", path.display())),
        Outcome::Updated => success(&format!("{what} updated in {} → {binary}", path.display())),
        Outcome::UpToDate => success(&format!("{what} already registered")),
        Outcome::Custom => warn(&format!(
            "{what} has a custom command in {} — left as is. The current binary is {binary}",
            path.display()
        )),
    }
    Ok(())
}

fn setup_skill() {
    match install_skill(&home().join(".claude").join("skills"), false) {
        Ok(SkillOutcome::Installed) => success("agent-bridge skill installed in ~/.claude/skills/"),
        Ok(SkillOutcome::Updated) => {
            success("agent-bridge skill updated (previous copy kept as SKILL.md.bak)")
        }
        Ok(SkillOutcome::UpToDate) => success("agent-bridge skill already up to date"),
        Ok(SkillOutcome::Customized) => {
            warn("agent-bridge skill has local changes — left as is (bridge-harness-skills --force replaces it)")
        }
        Err(e) => warn(&format!("Could not install agent-bridge skill: {e}")),
    }
}

async fn setup_nats() -> Result<(), String> {
    if !detect_nats_installed() {
        println!("  Install nats-server with:\n");
        for line in get_nats_install_instructions().lines() {
            println!("    {line}");
        }
        println!();
        return Err("nats-server not found in PATH".to_string());
    }
    success("nats-server detected");

    if check_nats_running(4222).await {
        success("NATS server is running");
        return Ok(());
    }
    warn("NATS server is not running");

    let should_start = std::io::stdin().is_terminal() && {
        print!("  Start it now? [Y/n] ");
        std::io::stdout().flush().ok();
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer).is_ok()
            && matches!(answer.trim().to_lowercase().as_str(), "" | "y" | "yes")
    };
    if !should_start {
        println!("\n  To start NATS manually:\n    nats-server -js -a 127.0.0.1 &\n");
        return Ok(());
    }
    match start_nats_server() {
        Ok(()) => {
            tokio::time::sleep(std::time::Duration::from_millis(800)).await;
            if check_nats_running(4222).await {
                success("NATS server started");
            } else {
                warn("NATS server may not have started — continuing anyway");
            }
        }
        Err(err) => warn(&format!("Could not start NATS: {err}")),
    }
    Ok(())
}

async fn run() -> Result<(), String> {
    if which("claude").is_none() {
        return Err("Claude Code not found. Install it first: https://claude.ai/code".to_string());
    }
    success("Claude Code detected");

    // Check both files before changing either, so a broken one never leaves
    // Claude Code half configured.
    let claude_json = home().join(".claude.json");
    let settings = claude_settings_path();
    read_json(&claude_json)?;
    read_json(&settings)?;

    setup_nats().await?;
    register("MCP server", &claude_json, "bridge-harness-mcp", register_mcp)?;
    register("Rewake hook", &settings, "bridge-rewake", register_hook)?;
    setup_skill();
    Ok(())
}

#[tokio::main]
async fn main() {
    println!("\n🌉 bridge-harness setup\n");
    if let Err(err) = run().await {
        error(&err);
        std::process::exit(1);
    }
    println!("\n✅ Setup complete! Restart Claude Code to activate the bridge.\n");
}
