//! Windows SMB sharing through `net share` for a mounted read-only volume.
//!
//! The GUI and standalone CLI commands `fs_share_mount` and `fs_unshare_mount` share this logic for
//! invocation, name sanitization, and errors. Creating a share requires administrator privileges
//! and Windows file and printer sharing. [`net_share_failure`] turns failures into actionable
//! Chinese diagnostics.

#![cfg(target_os = "windows")]

use std::process::Command;

use anyhow::{Context, Result};

/// Result of a successful `net share` creation.
#[derive(Debug, Clone)]
pub struct WindowsShare {
    pub share_name: String,
    pub local_path: String,
    pub unc_path: String,
}

/// Publish `local_path`, a drive root or directory mount point, as a read-only LAN share.
pub fn create_share(share_name: &str, local_path: &str) -> Result<WindowsShare> {
    let output = Command::new("net")
        .args([
            "share",
            &format!("{share_name}={local_path}"),
            "/CACHE:None",
            "/REMARK:LovelyCarve read-only mount",
        ])
        .output()
        .context("无法启动 net share")?;
    if !output.status.success() {
        return Err(net_share_failure("创建局域网共享失败", &output));
    }
    Ok(WindowsShare {
        share_name: share_name.to_string(),
        local_path: local_path.to_string(),
        unc_path: format!("\\\\{}\\{share_name}", local_host_name()),
    })
}

/// Delete a LAN share created by [`create_share`].
pub fn delete_share(share_name: &str) -> Result<()> {
    let output = Command::new("net")
        .args(["share", share_name, "/delete", "/y"])
        .output()
        .context("无法启动 net share /delete")?;
    if output.status.success() {
        Ok(())
    } else {
        Err(net_share_failure("取消局域网共享失败", &output))
    }
}

/// Turn the `net share` process output into an actionable error. Match GUI share naming: default an
/// empty `input` to `LC_` plus the first eight characters of the mount ID, replace Windows-reserved
/// characters with underscores, trim leading and trailing whitespace and dots, and cap at 80
/// characters.
pub fn sanitized_share_name(input: Option<&str>, mount_id: &str) -> String {
    let fallback = format!("LC_{}", mount_id.chars().take(8).collect::<String>());
    let raw = input.unwrap_or("").trim();
    let source = if raw.is_empty() {
        fallback.as_str()
    } else {
        raw
    };
    let mut name = source
        .chars()
        .map(|ch| {
            if ch.is_control()
                || matches!(
                    ch,
                    '"' | '/'
                        | '\\'
                        | '['
                        | ']'
                        | ':'
                        | '|'
                        | '<'
                        | '>'
                        | '+'
                        | '='
                        | ';'
                        | ','
                        | '?'
                        | '*'
                )
            {
                '_'
            } else {
                ch
            }
        })
        .collect::<String>()
        .trim()
        .trim_matches('.')
        .to_string();
    if name.is_empty() {
        name = fallback;
    }
    if name.chars().count() > 80 {
        name = name.chars().take(80).collect();
    }
    name
}

fn local_host_name() -> String {
    std::env::var("COMPUTERNAME")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "localhost".to_string())
}

fn net_share_failure(operation: &str, output: &std::process::Output) -> anyhow::Error {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = format!("{stdout}\n{stderr}").trim().to_string();
    let message = if detail.is_empty() {
        format!(
            "{operation}：net share 退出码 {}。请确认以管理员权限运行，并启用 Windows 文件和打印机共享。",
            output.status
        )
    } else {
        format!("{operation}：{detail}。请确认以管理员权限运行，并启用 Windows 文件和打印机共享。")
    };
    anyhow::anyhow!(message)
}

#[cfg(test)]
mod tests {
    use super::sanitized_share_name;

    #[test]
    fn share_name_sanitizes_windows_reserved_chars() {
        assert_eq!(
            sanitized_share_name(Some("  分区:0 / FAT32?  "), "abcdef12-3456"),
            "分区_0 _ FAT32_"
        );
        assert_eq!(
            sanitized_share_name(Some("..."), "abcdef12-3456"),
            "LC_abcdef12"
        );
        assert_eq!(sanitized_share_name(None, "abcdef12-3456"), "LC_abcdef12");
    }
}
