//! systemd unit の文字列（docs/design/03_architecture.md「配置」）。

pub const UNIT_PATH: &str = "/etc/systemd/system/remoru.service";
pub const UNIT_NAME: &str = "remoru.service";

/// 改行などの制御文字を含むか。unit の行を増やして設定を注入できてしまうので、埋め込む値は事前に弾く。
pub fn has_control_chars(value: &str) -> bool {
    value.chars().any(char::is_control)
}

/// systemd の引用規則に合わせて `"` と `\` をエスケープし、`%`（specifier）を `%%` にする。
fn quote(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
}

/// `User=<実行者>`、`Environment=PATH=`（実行者のログインシェルの PATH）、
/// 指定があれば `REMORU_PORT` / `REMORU_DATA_DIR`、`ExecStart=<実行ファイル> host serve`、
/// `Restart=on-failure`、`WantedBy=multi-user.target`。
pub fn unit_text(
    user: &str,
    executable: &str,
    path: &str,
    port: Option<u16>,
    data_dir: Option<&str>,
) -> String {
    let mut unit = format!(
        "[Unit]\nDescription=Remoru Host\nAfter=network.target\n\n[Service]\nUser={}\nEnvironment=\"PATH={}\"\n",
        quote(user),
        quote(path)
    );
    if let Some(port) = port {
        unit.push_str(&format!("Environment=\"REMORU_PORT={port}\"\n"));
    }
    if let Some(data_dir) = data_dir {
        unit.push_str(&format!(
            "Environment=\"REMORU_DATA_DIR={}\"\n",
            quote(data_dir)
        ));
    }
    // ExecStart では `$` も展開されるので `$$` にする
    let exec = quote(executable).replace('$', "$$");
    unit.push_str(&format!(
        "ExecStart=\"{exec}\" host serve\nRestart=on-failure\n\n[Install]\nWantedBy=multi-user.target\n"
    ));
    unit
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_contains_login_path_and_selected_environment() {
        let unit = unit_text(
            "alice",
            "/usr/bin/remoru",
            "/home/alice/.local/bin:/usr/bin",
            Some(1234),
            Some("/home/alice/data"),
        );
        assert!(unit.contains("User=alice\n"));
        assert!(unit.contains("Environment=\"PATH=/home/alice/.local/bin:/usr/bin\"\n"));
        assert!(unit.contains("Environment=\"REMORU_PORT=1234\"\n"));
        assert!(unit.contains("Environment=\"REMORU_DATA_DIR=/home/alice/data\"\n"));
        assert!(unit.contains("ExecStart=\"/usr/bin/remoru\" host serve\n"));
        assert!(unit.contains("Restart=on-failure\n"));
        assert!(unit.contains("[Install]\nWantedBy=multi-user.target\n"));
    }

    #[test]
    fn unit_omits_unset_environment() {
        let unit = unit_text("alice", "/usr/bin/remoru", "/usr/bin", None, None);
        assert!(!unit.contains("REMORU_PORT"));
        assert!(!unit.contains("REMORU_DATA_DIR"));
    }

    #[test]
    fn unit_escapes_specials() {
        let unit = unit_text("alice", "/opt/we ird/r$moru", "/a\"b:/c%d", None, None);
        // systemd の引用規則：" と \ はエスケープ、% は %%、ExecStart の $ は $$
        assert!(unit.contains("Environment=\"PATH=/a\\\"b:/c%%d\"\n"));
        assert!(unit.contains("ExecStart=\"/opt/we ird/r$$moru\" host serve\n"));
    }
}
