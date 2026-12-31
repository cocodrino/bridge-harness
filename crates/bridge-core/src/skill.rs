//! The `agent-bridge` skill, embedded so every install method can write it.

use std::path::Path;

pub const SKILL: &str = include_str!("../../../skills/agent-bridge/SKILL.md");

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillOutcome {
    Installed,
    /// Another version was there; it was kept as `SKILL.md.bak`.
    Updated,
    UpToDate,
    /// Same version, different text: the user's own edits.
    Customized,
}

fn version(skill: &str) -> Option<&str> {
    skill.lines().find_map(|line| line.strip_prefix("version:")).map(str::trim)
}

/// Write the skill to `<skills_dir>/agent-bridge/SKILL.md`. Never discards a
/// copy that differs from ours: with `force` or a version change it is backed up.
pub fn install_skill(skills_dir: &Path, force: bool) -> std::io::Result<SkillOutcome> {
    let dir = skills_dir.join("agent-bridge");
    let dest = dir.join("SKILL.md");
    let outcome = match std::fs::read_to_string(&dest) {
        Ok(current) if current == SKILL => return Ok(SkillOutcome::UpToDate),
        Ok(current) if !force && version(&current) == version(SKILL) => {
            return Ok(SkillOutcome::Customized)
        }
        Ok(_) => {
            std::fs::rename(&dest, dir.join("SKILL.md.bak"))?;
            SkillOutcome::Updated
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => SkillOutcome::Installed,
        Err(e) => return Err(e),
    };
    std::fs::create_dir_all(&dir)?;
    std::fs::write(&dest, SKILL)?;
    Ok(outcome)
}
