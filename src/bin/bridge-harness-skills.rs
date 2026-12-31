//! `bridge-harness-skills` — install the agent-bridge skill into agent skill
//! directories.

use std::io::Write;
use std::path::PathBuf;

use bridge_core::config::which;
use bridge_core::skill::{install_skill, SkillOutcome};

struct Agent {
    name: &'static str,
    skills_dir: PathBuf,
    detect: fn() -> bool,
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

fn agents() -> Vec<Agent> {
    vec![
        Agent {
            name: "Claude Code",
            skills_dir: home().join(".claude").join("skills"),
            detect: || home().join(".claude").exists() || which("claude").is_some(),
        },
        Agent {
            name: "Pi",
            skills_dir: home().join(".pi").join("agent").join("skills"),
            detect: || home().join(".pi").join("agent").exists() || which("pi").is_some(),
        },
        Agent {
            name: "Codex CLI",
            skills_dir: home().join(".codex").join("skills"),
            detect: || home().join(".codex").exists() || which("codex").is_some(),
        },
    ]
}

fn is_installed(agent: &Agent) -> bool {
    agent.skills_dir.join("agent-bridge").join("SKILL.md").exists()
}

fn is_tty() -> bool {
    unsafe { libc::isatty(libc::STDIN_FILENO) == 1 }
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let force = args.iter().any(|a| a == "--force" || a == "-f");
    let all = args.iter().any(|a| a == "--all" || a == "-a");

    log("\n🌉 Install the agent-bridge skill\n");
    let agents = agents();
    for (i, agent) in agents.iter().enumerate() {
        let mut tags: Vec<&str> = Vec::new();
        if !(agent.detect)() {
            tags.push("not detected");
        }
        if is_installed(agent) {
            tags.push("already installed");
        }
        let suffix = if tags.is_empty() {
            String::new()
        } else {
            format!("  ({})", tags.join(", "))
        };
        log(&format!("  {}) {:<12}{}", i + 1, agent.name, suffix));
    }

    let detected: Vec<&Agent> = agents.iter().filter(|a| (a.detect)()).collect();
    let chosen: Vec<&Agent> = if all {
        agents.iter().collect()
    } else if !is_tty() {
        log(&format!(
            "\nNon-interactive — installing to: {}",
            if detected.is_empty() {
                "(none)".to_string()
            } else {
                detected.iter().map(|a| a.name).collect::<Vec<_>>().join(", ")
            }
        ));
        if detected.is_empty() {
            agents.iter().collect()
        } else {
            detected
        }
    } else {
        print!("\nInstall to which? (comma-separated numbers, 'all', or Enter for all detected): ");
        std::io::stdout().flush().ok();
        let mut answer = String::new();
        let _ = std::io::stdin().read_line(&mut answer);
        let answer = answer.trim();
        if answer.is_empty() {
            detected
        } else if answer.eq_ignore_ascii_case("all") {
            agents.iter().collect()
        } else {
            answer
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter_map(|n| n.parse::<usize>().ok())
                .filter_map(|n| agents.get(n.checked_sub(1)?))
                .collect::<Vec<_>>()
                .into_iter()
                .collect::<Vec<_>>()
        }
    };

    if chosen.is_empty() {
        log("\nNothing selected. Exiting.\n");
        return;
    }
    log("");
    for agent in &chosen {
        let (mark, result) = match install_skill(&agent.skills_dir, force) {
            Ok(SkillOutcome::Installed) => ('✓', "installed".to_string()),
            Ok(SkillOutcome::Updated) => ('✓', "updated (previous copy kept as SKILL.md.bak)".to_string()),
            Ok(SkillOutcome::UpToDate) => ('✓', "already up to date".to_string()),
            Ok(SkillOutcome::Customized) => ('⚠', "has local changes — skipped (--force replaces it)".to_string()),
            Err(e) => ('✗', format!("could not install in {}: {e}", agent.skills_dir.display())),
        };
        log(&format!("  {mark} {}: {result}", agent.name));
    }
    log("\nDone. Restart the agent to load the skill.\n");
}

fn log(msg: &str) {
    println!("{msg}");
}
