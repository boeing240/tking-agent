use crate::config::{Config, Policy};

pub struct PermissionEngine {
    config: Config,
}

impl PermissionEngine {
    pub fn new(config: Config) -> PermissionEngine {
        PermissionEngine { config }
    }

    pub fn policy(&self, tool: &str) -> Policy {
        self.config.policy(tool)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deny_and_ask_come_from_config() {
        let mut config = Config::default();
        config.permissions.insert("read".to_owned(), Policy::Deny);
        let engine = PermissionEngine::new(config);
        assert_eq!(engine.policy("read"), Policy::Deny);
        assert_eq!(engine.policy("shell"), Policy::Ask);
    }
}
