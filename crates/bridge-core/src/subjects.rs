//! NATS subject layout.
//!
//! Port of `src/shared/subjects.ts`.
//!
//! Routing model:
//! - DMs and discovery (registry / presence / system) are GLOBAL — not namespaced
//!   by project — so any agent can message or find any other agent by identity,
//!   even across git worktrees / projects.
//! - Rooms stay project-scoped, so each worktree keeps an isolated lobby.

#[derive(Debug, Clone, Copy)]
pub struct Subjects;

pub const fn subjects() -> Subjects {
    Subjects
}

impl Subjects {
    pub fn room(&self, project: &str, room: &str) -> String {
        format!("bridge.{project}.room.{room}")
    }

    pub fn room_wildcard(&self, project: &str) -> String {
        format!("bridge.{project}.room.*")
    }

    pub fn dm(&self, agent_id: &str) -> String {
        format!("bridge.dm.{agent_id}")
    }

    pub fn presence(&self) -> &'static str {
        "bridge.presence"
    }

    pub fn registry(&self) -> &'static str {
        "bridge.registry"
    }

    pub fn system(&self) -> &'static str {
        "bridge.system"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subjects_match_ts_layout() {
        let s = subjects();
        assert_eq!(s.room("proj", "lobby"), "bridge.proj.room.lobby");
        assert_eq!(s.room_wildcard("proj"), "bridge.proj.room.*");
        assert_eq!(s.dm("pi-123"), "bridge.dm.pi-123");
        assert_eq!(s.presence(), "bridge.presence");
        assert_eq!(s.registry(), "bridge.registry");
        assert_eq!(s.system(), "bridge.system");
    }
}
