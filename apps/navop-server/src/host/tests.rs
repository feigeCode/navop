use super::*;
use std::fs;

#[test]
fn server_policy_requires_explicit_writes() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::load(dir.path()).unwrap();
    assert_eq!(
        config.permission_mode(),
        public_mcp::permissions::PermissionMode::Deny
    );
    assert!(!config.tools.ssh);
    assert!(!config.writable("db.exec"));
    let path = dir.path().join("server.toml");
    fs::write(&path, "[permissions]\nmode='allowlist'\nallow=['db.exec']").unwrap();
    let config = Config::load(dir.path()).unwrap();
    assert!(config.writable("db.exec"));
    assert!(!config.writable("ssh.exec"));
    assert!(!config.writable("redis.command"));
    fs::write(path, "[permissions]\nmode='typo'").unwrap();
    assert!(Config::load(dir.path()).is_err());
}

#[test]
fn transfers_are_limited_to_staged_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join("example");
    assert!(transfer_allowed(root, &path, true));
    assert!(!transfer_allowed(root, &path, false));
    fs::write(&path, b"example").unwrap();
    assert!(transfer_allowed(root, &path, false));
    assert!(!transfer_allowed(root, &root.join("../example"), true));
    assert!(!transfer_allowed(root, root, true));
    #[cfg(unix)]
    {
        let link = root.join("link");
        std::os::unix::fs::symlink(path, &link).unwrap();
        assert!(!transfer_allowed(root, &link, false));
        assert!(!transfer_allowed(root, &link, true));
    }
}
