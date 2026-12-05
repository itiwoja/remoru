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
) -> Result<String, String> {
    // 最後の守り：改行などがあると unit の行を足して設定を注入できる
    let values = [user, executable, path]
        .into_iter()
        .chain(data_dir)
        .collect::<Vec<_>>();
    if values.iter().any(|v| has_control_chars(v)) {
        return Err("unit に書く値に改行などの制御文字が含まれています".to_string());
    }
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
    Ok(unit)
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
        )
        .unwrap();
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
        let unit = unit_text("alice", "/usr/bin/remoru", "/usr/bin", None, None).unwrap();
        assert!(!unit.contains("REMORU_PORT"));
        assert!(!unit.contains("REMORU_DATA_DIR"));
    }

    #[test]
    fn unit_escapes_specials() {
        let unit = unit_text("alice", "/opt/we ird/r$moru", "/a\"b:/c%d", None, None).unwrap();
        // systemd の引用規則：" と \ はエスケープ、% は %%、ExecStart の $ は $$
        assert!(unit.contains("Environment=\"PATH=/a\\\"b:/c%%d\"\n"));
        assert!(unit.contains("ExecStart=\"/opt/we ird/r$$moru\" host serve\n"));
    }

    #[test]
    fn unit_rejects_control_characters_in_any_value() {
        for (user, exe, path, dir) in [
            ("al\nice", "/x", "/p", None),
            ("alice", "/x\ny", "/p", None),
            ("alice", "/x", "/p\nUser=root\n#", None),
            ("alice", "/x", "/p", Some("/d\r")),
            ("alice", "/x", "/p\x07", None),
        ] {
            assert!(unit_text(user, exe, path, None, dir).is_err(), "{path:?}");
        }
    }
}
