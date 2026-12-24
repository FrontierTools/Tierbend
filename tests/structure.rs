//! 结构守卫：目录归属、资源嵌入、文档链接、地图覆盖与旧路径回流。
//!
//! 这些断言不验证业务行为，只保证“地图上写的位置就是代码的位置”，
//! 让目录整理和后续搬迁有红灯兜底。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(rel: &str) -> String {
    fs::read_to_string(root().join(rel)).unwrap_or_else(|e| panic!("读取 {rel} 失败: {e}"))
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(&path, out);
        } else {
            out.push(path);
        }
    }
}

#[test]
fn source_modules_follow_domain_layout() {
    // 每个域目录都应有 mod.rs 并声明本域模块。
    let domains = ["foundation", "protocol", "scheduling", "gateway"];
    for domain in domains {
        let mod_path = root().join("src").join(domain).join("mod.rs");
        assert!(mod_path.is_file(), "缺少 src/{domain}/mod.rs");
        let text = fs::read_to_string(&mod_path).unwrap();
        let mut files: Vec<String> = fs::read_dir(root().join("src").join(domain))
            .unwrap()
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if p.extension().and_then(|s| s.to_str()) == Some("rs") {
                    let stem = p.file_stem().unwrap().to_string_lossy().to_string();
                    (stem != "mod").then_some(stem)
                } else {
                    None
                }
            })
            .collect();
        files.sort();
        for f in files {
            assert!(
                text.contains(&format!("pub mod {f};")),
                "src/{domain}/mod.rs 未声明 {f}"
            );
        }
    }

    // src 根下只允许入口文件与域目录。
    let mut stray = Vec::new();
    for entry in fs::read_dir(root().join("src")).unwrap().flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if path.is_dir() {
            if !domains.contains(&name.as_str()) {
                stray.push(name);
            }
        } else if name.ends_with(".rs") && name != "lib.rs" && name != "main.rs" {
            stray.push(name);
        }
    }
    assert!(stray.is_empty(), "src 根下存在未归域的条目: {stray:?}");

    // 旧布局路径不得回流。
    for old in [
        "agents",
        "icons",
        "presets.yaml",
        "Tierbend.png",
        "src/config.rs",
        "src/config_edit.rs",
        "src/i18n.rs",
        "src/network.rs",
        "src/store.rs",
        "src/usage.rs",
        "src/model_fetch.rs",
        "src/translate.rs",
        "src/upstream.rs",
        "src/official_quota.rs",
        "src/quota_live.rs",
        "src/runtime.rs",
        "src/agents.rs",
        "src/analytics.rs",
        "src/server.rs",
        "tests/integration.rs",
    ] {
        assert!(
            !root().join(old).exists(),
            "旧路径回流: {old} 应已迁移"
        );
    }
}

#[test]
fn embedded_resources_resolve_from_new_locations() {
    let mut files = Vec::new();
    walk(&root().join("src"), &mut files);
    let mut checked = 0usize;
    for file in files {
        if file.extension().and_then(|s| s.to_str()) != Some("rs") {
            continue;
        }
        let text = fs::read_to_string(&file).unwrap();
        for (idx, line) in text.lines().enumerate() {
            for pat in ["include_str!(\"", "include_bytes!(\""] {
                let Some(pos) = line.find(pat) else { continue };
                let rest = &line[pos + pat.len()..];
                let Some(end) = rest.find('"') else { continue };
                let target = &rest[..end];
                let resolved = file.parent().unwrap().join(target);
                assert!(
                    resolved.is_file(),
                    "{}:{} 嵌入资源不存在: {target}",
                    file.display(),
                    idx + 1
                );
                let canon = fs::canonicalize(&resolved).unwrap();
                let base = fs::canonicalize(root()).unwrap();
                assert!(
                    canon.starts_with(&base),
                    "{}:{} 嵌入资源越出仓库: {target}",
                    file.display(),
                    idx + 1
                );
                checked += 1;
            }
        }
    }
    assert!(checked >= 50, "只检查到 {checked} 个嵌入资源，扫描可能失效");
}

#[test]
fn asset_manifests_and_logos_are_wired() {
    // 所有 Agent 清单都被内嵌。
    let agents_src = read("src/gateway/agents.rs");
    let mut manifests: BTreeSet<String> = fs::read_dir(root().join("assets/agents"))
        .unwrap()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            (p.extension().and_then(|s| s.to_str()) == Some("yaml"))
                .then(|| p.file_name().unwrap().to_string_lossy().to_string())
        })
        .collect();
    assert_eq!(manifests.len(), 18, "agent 清单数量变化: {manifests:?}");
    for name in manifests.iter() {
        assert!(
            agents_src.contains(&format!("assets/agents/{name}")),
            "assets/agents/{name} 未登记到 BUILTIN_AGENTS"
        );
    }
    manifests.clear();

    // 所有 logo 都必须被 server.rs 直接或经别名服务。
    let server = read("src/gateway/server.rs");
    let mut served: BTreeSet<String> = BTreeSet::new();
    for line in server.lines() {
        if let Some(pos) = line.find("web/logos/") {
            let rest = &line[pos + "web/logos/".len()..];
            if let Some(end) = rest.find('"') {
                served.insert(rest[..end].to_string());
            }
        }
    }
    // 已知别名：claude-desktop.svg 复用 claude.svg 内容，但路由名仍要存在。
    assert!(server.contains("\"claude-desktop.svg\""));
    for entry in fs::read_dir(root().join("web/logos")).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        assert!(
            served.contains(&name) || name == "claude-desktop.svg",
            "web/logos/{name} 未被 server.rs 服务"
        );
    }
}

#[test]
fn docs_links_and_prompt_blocks_stay_in_sync() {
    for doc in ["README.md", "README.zh-CN.md"] {
        let text = read(doc);
        // Markdown 本地链接必须存在。
        let mut i = 0;
        while let Some(pos) = text[i..].find("](") {
            let start = i + pos + 2;
            let Some(end) = text[start..].find(')') else { break };
            let target = &text[start..start + end];
            if !target.starts_with("http")
                && !target.starts_with('#')
                && !target.starts_with("mailto:")
            {
                let path = target.split('#').next().unwrap();
                assert!(
                    root().join(path).exists(),
                    "{doc} 链接目标不存在: {target}"
                );
            }
            i = start + end;
        }
        // 图片 src 必须存在。
        let mut i = 0;
        while let Some(pos) = text[i..].find("<img ") {
            let tag_end = text[i + pos..].find('>').unwrap() + i + pos;
            let tag = &text[i + pos..tag_end];
            if let Some(s) = tag.find("src=\"") {
                let rest = &tag[s + 5..];
                let src = &rest[..rest.find('"').unwrap()];
                assert!(root().join(src).exists(), "{doc} 图片不存在: {src}");
            }
            i = tag_end;
        }
        assert!(text.contains("[`prompts/"), "{doc} 缺少提示词文件链接");
    }

    // README 内嵌提示词块与 prompts 文件一致。
    for (doc, prompt) in [
        ("README.md", "prompts/easyharness-tierbend.md"),
        ("README.zh-CN.md", "prompts/easyharness-tierbend.zh-CN.md"),
    ] {
        let readme = read(doc);
        let start = readme.find("```markdown\n").expect("README 缺少 markdown 块") + 12;
        let end = readme[start..].find("```").unwrap() + start;
        let embedded = readme[start..end].trim_end();
        assert_eq!(
            embedded,
            read(prompt).trim_end(),
            "{doc} 内嵌提示词与 {prompt} 不一致"
        );
    }

    // 地图入口存在且 CLAUDE.md 引入 AGENTS.md。
    let map = read("AGENTS.md");
    assert!(read("CLAUDE.md").contains("@AGENTS.md"));
    assert!(map.contains("assets/config/default.yaml"));
    assert!(map.contains("assets/config/presets.yaml"));
    assert!(map.contains("tests/common/mod.rs"));
    for domain in ["foundation", "protocol", "scheduling", "gateway"] {
        assert!(map.contains(&format!("src/{domain}/mod.rs")), "地图缺少 {domain}");
    }
    for sub in ["assets/agents/", "assets/config/", "assets/icons/", "assets/brand/"] {
        assert!(map.contains(sub), "地图缺少 {sub}");
    }

    // 地图中提到的测试目标与模块路径必须真实存在。
    let mut rest = map.as_str();
    while let Some(pos) = rest.find("--test ") {
        let tail = &rest[pos + 7..];
        let name: String = tail
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        assert!(
            root().join("tests").join(format!("{name}.rs")).is_file(),
            "地图引用了不存在的测试目标: {name}"
        );
        rest = &tail[name.len()..];
    }
    let mut rest = map.as_str();
    while let Some(pos) = rest.find("--lib ") {
        let tail = &rest[pos + 6..];
        let path: String = tail
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == ':')
            .collect();
        let file = path.replace("::", "/") + ".rs";
        assert!(
            root().join("src").join(&file).is_file(),
            "地图引用了不存在的模块: {path}"
        );
        rest = &tail[path.len()..];
    }
}

#[test]
fn docs_do_not_point_at_old_asset_paths() {
    let stale = [
        "<img src=\"Tierbend.png\"",
        "](presets.yaml)",
        "](agents/)",
        "\"../agents/",
        "\"../presets.yaml",
        "\"../icons/",
        "tests/integration.rs",
    ];
    for doc in ["README.md", "README.zh-CN.md"] {
        let text = read(doc);
        for pat in stale {
            assert!(
                !text.contains(pat),
                "{doc} 含旧路径引用: {pat}"
            );
        }
    }
    let map = read("AGENTS.md");
    assert!(!map.contains("tests/integration.rs"));
}

#[test]
fn version_is_consistent_across_manifests() {
    let cargo = read("Cargo.toml");
    let tauri = read("tauri.conf.json");
    let ver = cargo
        .lines()
        .find_map(|l| l.strip_prefix("version = \""))
        .and_then(|s| s.strip_suffix('"'))
        .expect("Cargo.toml 缺少 version");
    assert!(
        tauri.contains(&format!("\"version\": \"{ver}\"")),
        "tauri.conf.json 版本与 Cargo.toml({ver}) 不一致"
    );
}

#[test]
fn build_and_packaging_configs_point_at_existing_paths() {
    let tauri = read("tauri.conf.json");
    let start = tauri.find("\"icon\":").unwrap();
    let rest = &tauri[start..];
    let end = start + rest.find(']').unwrap() + 1;
    let icons = &tauri[start..end];
    for piece in icons.split('"').filter(|s| s.ends_with(".png") || s.ends_with(".ico")) {
        assert!(
            root().join(piece).is_file(),
            "tauri.conf.json 图标不存在: {piece}"
        );
    }

    let dockerfile = read("Dockerfile");
    for line in dockerfile.lines() {
        let line = line.trim();
        let src = if let Some(rest) = line.strip_prefix("COPY ") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            parts.get(1).copied()
        } else if line.starts_with("&& cp ") {
            line.split_whitespace().nth(2)
        } else {
            None
        };
        let Some(src) = src else { continue };
        if src.starts_with('/') || src.starts_with("target/") || src.starts_with('-') {
            continue;
        }
        assert!(
            root().join(src).exists(),
            "Dockerfile 引用了不存在的路径: {src}"
        );
    }

    let agents_src = read("src/gateway/agents.rs");
    assert_eq!(
        agents_src.matches("include_str!(\"../../assets/agents/").count(),
        18,
        "BUILTIN_AGENTS 应内嵌 18 个清单"
    );
}
