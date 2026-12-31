//! `remote/*` 的 Tauri 命令所依赖的**纯逻辑**：闸门与参数校验。
//!
//! **为什么这些不放 app-server**：app-server 是被 ssh 运送的那一端，把「怎么
//! 连远端」放进去等于让远端进程决定怎么连自己。而且开关关闭时远端可能跑着旧
//! 二进制，根本不认识这些方法。
//!
//! 命令本体在 `bridge.rs`（它们需要 `AppHandle` 与槽位表）；本模块只收那些
//! 不碰全局状态、可以穷举测试的判定。

use serde_json::Value;

use super::profile::{
    generate_server_id, host_is_safe, validate_profile_id, version_is_safe, RemoteServer,
};

/// 支持的远端 target 只有这三个。
///
/// 其余一律**显式拒绝**，不做「大概能跑」的猜测：二进制是按 target 编的，
/// 装错架构的后果是 `Exec format error`，而那个错误发生在远端、用户看不到。
pub const SUPPORTED_ARCHES: [&str; 3] = [
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "x86_64-unknown-linux-gnu",
];

/// 闸门：开关开着**且**构建是 dev。
///
/// 抽成纯函数才能测——真实调用里的两个输入都来自进程全局状态，而且测试二进制的
/// `build_kind()` 恒为 `release`，直接调它无法覆盖「开」的那条分支。
pub fn gate(flag_on: bool, build_kind: &str) -> bool {
    flag_on && build_kind == "dev"
}

/// 校验并归一化前端传来的 server。
///
/// `existing_ids` 是**排除掉被编辑的那一条**之后的已有 id 列表：编辑时前端会把
/// `id` 带回来，此时它自己出现在列表里不该导致它被改名为 `-2`。
///
/// 先做**所有**检查再返回第一个错误：逐个来回报错会让设置页反复弹不同的问题，
/// 用户改一个发现还有下一个。
pub fn validate_server_payload(
    raw: &Value,
    existing_ids: &[String],
) -> Result<RemoteServer, String> {
    let string_field = |key: &str| {
        raw.get(key)
            .and_then(|value| value.as_str())
            .map(str::to_string)
    };

    let host = string_field("host").unwrap_or_default();
    let host = host.trim().to_string();
    if !host_is_safe(&host) {
        return Err(format!(
            "host `{host}` must look like `user@host` with no shell metacharacters"
        ));
    }

    let port = match raw.get("port") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let parsed = value
                .as_u64()
                .ok_or_else(|| format!("port `{value}` must be an integer"))?;
            if !(1..=65535).contains(&parsed) {
                return Err(format!("port {parsed} is outside 1..=65535"));
            }
            Some(parsed as u16)
        }
    };

    let id = match string_field("id") {
        Some(id) if !id.trim().is_empty() => {
            let id = id.trim().to_string();
            validate_profile_id(&id).map_err(|error| error.to_string())?;
            id
        }
        _ => {
            // 新增：用 label（空则 host）派生一个合法且不冲突的 id。
            let label = string_field("label").unwrap_or_default();
            let seed = if label.trim().is_empty() {
                host.clone()
            } else {
                label
            };
            let candidate = generate_server_id(&seed, existing_ids);
            validate_profile_id(&candidate).map_err(|error| error.to_string())?;
            candidate
        }
    };

    let label = match string_field("label") {
        Some(label) if !label.trim().is_empty() => label.trim().to_string(),
        _ => host.clone(),
    };

    let remote_arch = match string_field("remote_arch") {
        Some(arch) if !arch.trim().is_empty() => {
            let arch = arch.trim().to_string();
            if !SUPPORTED_ARCHES.contains(&arch.as_str()) {
                return Err(format!(
                    "remote_arch `{arch}` has no prebuilt yi-agent binary; supported: {}",
                    SUPPORTED_ARCHES.join(", ")
                ));
            }
            Some(arch)
        }
        _ => None,
    };

    let binary_version = match string_field("binary_version") {
        Some(version) => {
            let version = version.trim().to_string();
            if version.is_empty() {
                None
            } else if !version_is_safe(&version) {
                return Err(format!(
                    "binary_version `{version}` may only contain letters, digits and . _ - (no `..`)"
                ));
            } else {
                Some(version)
            }
        }
        None => None,
    };

    // `workspaces` 只由 `remote_workspace_add/remove` 维护；编辑表单的 payload
    // 不参与它，`remote_upsert` 会为已有服务器保留原列表。
    Ok(RemoteServer {
        id,
        label,
        host,
        port,
        remote_arch,
        binary_version,
        workspaces: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn payload() -> Value {
        json!({
            "label": "prod gpu",
            "host": "dev@10.0.0.5",
            "port": 2222,
            "remote_arch": "x86_64-unknown-linux-gnu",
            "binary_version": "0.1.19"
        })
    }

    /// 三条闸门乘积：flag 关、非 dev、nogit 都必须关。
    #[test]
    fn remote_commands_are_absent_unless_dev_and_flagged() {
        assert!(!gate(true, "release"));
        assert!(!gate(false, "dev"));
        assert!(gate(true, "dev"));
    }

    /// `build_kind != "dev"` 一律关。nogit 是「非 git 的 dev 构建」，
    /// 它同样没经过验证流程，不能当 dev 用。
    #[test]
    fn a_nogit_build_is_treated_like_release() {
        assert!(!gate(true, "nogit"));
        assert!(!gate(true, ""));
    }

    #[test]
    fn a_valid_payload_round_trips() {
        let server = validate_server_payload(&payload(), &[]).unwrap();
        assert_eq!(server.id, "prod-gpu");
        assert_eq!(server.label, "prod gpu");
        assert_eq!(server.host, "dev@10.0.0.5");
        assert_eq!(server.port, Some(2222));
        assert_eq!(
            server.remote_arch.as_deref(),
            Some("x86_64-unknown-linux-gnu")
        );
        assert_eq!(server.binary_version.as_deref(), Some("0.1.19"));
    }

    /// 最小 payload：只要 host，其余全部缺省。
    #[test]
    fn host_alone_is_enough() {
        let server = validate_server_payload(&json!({"host": "dev@build"}), &[]).unwrap();
        assert_eq!(server.id, "dev-build");
        assert_eq!(server.label, "dev@build", "label falls back to host");
        assert_eq!(server.port, None);
        assert_eq!(server.remote_arch, None);
        assert_eq!(server.binary_version, None);
    }

    #[test]
    fn a_missing_host_is_rejected() {
        assert!(validate_server_payload(&json!({}), &[]).is_err());
        assert!(validate_server_payload(&json!({"host": "  "}), &[]).is_err());
    }

    /// host 会被拼进 ssh 命令行：任何 shell 元字符都必须在这里被拦下。
    #[test]
    fn a_host_with_shell_metacharacters_is_rejected() {
        for host in [
            "dev@host; id",
            "dev@host$(id)",
            "dev@host`id`",
            "dev@host|x",
            "-oProxyCommand=evil",
        ] {
            let mut raw = payload();
            raw["host"] = json!(host);
            assert!(
                validate_server_payload(&raw, &[]).is_err(),
                "host `{host}` must be rejected"
            );
        }
    }

    #[test]
    fn an_explicit_id_is_validated() {
        let mut raw = payload();
        raw["id"] = json!("Bad_ID");
        let error = validate_server_payload(&raw, &[]).unwrap_err();
        assert!(error.contains("Bad_ID"), "{error}");

        raw["id"] = json!("prod-gpu");
        assert_eq!(validate_server_payload(&raw, &[]).unwrap().id, "prod-gpu");
    }

    /// 编辑既有条目：id 自己不在 `existing_ids` 里（调用方排除掉它），
    /// 因此不会被改名。
    #[test]
    fn an_edit_keeps_its_own_id() {
        let mut raw = payload();
        raw["id"] = json!("prod-gpu");
        let others = vec!["other".to_string()];
        assert_eq!(
            validate_server_payload(&raw, &others).unwrap().id,
            "prod-gpu"
        );
    }

    #[test]
    fn a_generated_id_dodges_existing_ones() {
        let existing = vec!["prod-gpu".to_string()];
        let server = validate_server_payload(&payload(), &existing).unwrap();
        assert_eq!(server.id, "prod-gpu-2");
    }

    #[test]
    fn port_must_be_in_range() {
        for bad in [json!(0), json!(65536), json!(70000)] {
            let mut raw = payload();
            raw["port"] = bad.clone();
            assert!(
                validate_server_payload(&raw, &[]).is_err(),
                "port {bad} must be rejected"
            );
        }
        let mut raw = payload();
        raw["port"] = json!("22");
        assert!(validate_server_payload(&raw, &[]).is_err(), "a string port");

        let mut raw = payload();
        raw["port"] = serde_json::Value::Null;
        assert_eq!(validate_server_payload(&raw, &[]).unwrap().port, None);
    }

    #[test]
    fn an_unsupported_arch_is_rejected() {
        let mut raw = payload();
        raw["remote_arch"] = json!("aarch64-unknown-linux-gnu");
        let error = validate_server_payload(&raw, &[]).unwrap_err();
        assert!(error.contains("aarch64-unknown-linux-gnu"), "{error}");
        // 报错里必须列出支持清单，否则用户不知道该填什么。
        assert!(error.contains("x86_64-unknown-linux-gnu"), "{error}");

        // 空串等价于「还没探测出来」。
        let mut raw = payload();
        raw["remote_arch"] = json!("");
        assert_eq!(
            validate_server_payload(&raw, &[]).unwrap().remote_arch,
            None
        );
    }

    #[test]
    fn a_blank_binary_version_normalizes_to_none() {
        for blank in ["", "   "] {
            let mut raw = payload();
            raw["binary_version"] = json!(blank);
            assert_eq!(
                validate_server_payload(&raw, &[]).unwrap().binary_version,
                None
            );
        }
    }

    #[test]
    fn an_unsafe_binary_version_is_rejected() {
        for bad in ["../../etc/passwd", "1;2", "1 2", "0.1.19/../x"] {
            let mut raw = payload();
            raw["binary_version"] = json!(bad);
            assert!(
                validate_server_payload(&raw, &[]).is_err(),
                "version `{bad}` must be rejected"
            );
        }
    }

    /// 空 label 退回 host：卡片上不能出现一个没有标题的条目。
    #[test]
    fn a_blank_label_falls_back_to_the_host() {
        for label in ["", "   "] {
            let mut raw = payload();
            raw["label"] = json!(label);
            assert_eq!(
                validate_server_payload(&raw, &[]).unwrap().label,
                "dev@10.0.0.5"
            );
        }
    }
}
