mod common;
use common::*;

#[tokio::test]
async fn claude_code_injection_cleans_conflicting_env_and_restores() {
    let fake = start_fake().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let claude_dir = home.join(".claude");
    std::fs::create_dir_all(&claude_dir).unwrap();
    let original = r#"{"model":"claude-haiku-5-5","primaryModel":"claude-sonnet-5","env":{"ANTHROPIC_API_KEY":"sk-old","ANTHROPIC_CUSTOM_HEADERS":"X-Old: 1","ANTHROPIC_BEDROCK_BASE_URL":"https://bedrock.example","KEEP":"1"}}"#;
    std::fs::write(claude_dir.join("settings.json"), original).unwrap();
    let cfg_path = tmp.path().join("config.yaml");
    let cfg_yaml = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    std::fs::write(&cfg_path, &cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("missing"))
        .with_localappdata(tmp.path().join("local"))
        .with_appdata(tmp.path().join("roaming"))
        .with_state_path(tmp.path().join("state/agents.json"));

    runtime.enable(&cfg, "claude-code", None).unwrap();
    let injected: Value =
        serde_json::from_str(&std::fs::read_to_string(claude_dir.join("settings.json")).unwrap()).unwrap();
    assert_eq!(injected["env"]["ANTHROPIC_BASE_URL"], "http://127.0.0.1:0");
    assert_eq!(injected["env"]["ANTHROPIC_AUTH_TOKEN"], "test-key");
    assert_eq!(injected["env"]["CLAUDE_CODE_SUBAGENT_MODEL"], "tb-claude-m-resp[1m]");
    assert_eq!(injected["env"]["CLAUDE_CODE_SUBAGENT_MODEL_FORCE"], "1");
    assert_eq!(injected["env"]["CLAUDE_CODE_AUTO_MODE_SERVER"], "0");
    assert_eq!(injected["hasCompletedOnboarding"], true);
    // 不再写主模型；四个槽位别名环境变量全部指向聚合池模型 id（子 Agent 走池内调度）
    assert!(injected["env"].get("ANTHROPIC_MODEL").is_none(), "{injected}");
    for key in [
        "ANTHROPIC_DEFAULT_HAIKU_MODEL",
        "ANTHROPIC_DEFAULT_SONNET_MODEL",
        "ANTHROPIC_DEFAULT_OPUS_MODEL",
        "ANTHROPIC_DEFAULT_FABLE_MODEL",
        "ANTHROPIC_SMALL_FAST_MODEL",
    ] {
        assert_eq!(injected["env"][key], "tb-claude-m-resp[1m]", "{key} in {injected}");
    }
    for key in [
        "ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME",
        "ANTHROPIC_DEFAULT_SONNET_MODEL_NAME",
        "ANTHROPIC_DEFAULT_OPUS_MODEL_NAME",
        "ANTHROPIC_DEFAULT_FABLE_MODEL_NAME",
    ] {
        assert!(injected["env"].get(key).is_none(), "{key} in {injected}");
    }
    assert_eq!(injected["modelPicker"]["replaceBuiltInOptions"], false);
    let options = injected["modelPicker"]["options"].as_array().unwrap();
    assert_eq!(options.len(), 2, "{injected}");
    assert_eq!(options[0]["model"], "tb-claude-m-resp[1m]");
    assert_eq!(options[0]["label"], "m-resp（go）");
    assert_eq!(options[0]["description"], "go · upstream-ok · 1M");
    assert_eq!(options[0]["behavesAs"], "claude-sonnet-5-5");
    assert_eq!(options[1]["model"], "tb-claude-m-chat[1m]");
    assert_eq!(options[1]["label"], "m-chat（ds）");
    assert_eq!(injected["env"]["KEEP"], "1");
    assert!(injected.get("model").is_none(), "{injected}");
    assert!(injected.get("primaryModel").is_none(), "{injected}");
    assert!(injected["env"].get("ANTHROPIC_API_KEY").is_none(), "{injected}");
    assert!(injected["env"].get("ANTHROPIC_CUSTOM_HEADERS").is_none(), "{injected}");

    runtime.disable("claude-code").unwrap();
    assert_eq!(
        std::fs::read_to_string(claude_dir.join("settings.json")).unwrap(),
        original
    );
}

#[tokio::test]
async fn agent_injection_roundtrip_with_temp_home() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    std::fs::write(
        home.join(".claude/settings.json"),
        r#"{"permissions":{"allow":["Read"]},"env":{"KEEP":"1"}}"#,
    )
    .unwrap();
    std::fs::write(
        home.join(".codex/config.toml"),
        "approval_policy = \"on-request\"\n",
    )
    .unwrap();
    let localappdata = tmp.path().join("localappdata");
    std::fs::create_dir_all(localappdata.join("Claude-3p/configLibrary")).unwrap();
    std::fs::write(
        localappdata.join("Claude-3p/configLibrary/_meta.json"),
        r#"{"appliedId":"other","entries":[{"id":"other","name":"Other"}]}"#,
    )
    .unwrap();
    std::fs::write(
        localappdata.join("Claude-3p/claude_desktop_config.json"),
        r#"{"deploymentMode":"1p","keep":true}"#,
    )
    .unwrap();
    std::fs::create_dir_all(home.join(".gemini/config")).unwrap();
    std::fs::write(home.join(".gemini/config/config.json"), r#"{"keep":1}"#).unwrap();

    let cfg_path = tmp.path().join("config.yaml");
    let cfg_yaml = base_cfg(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:1/v1
    auth: bearer
    accounts:
      - name: Go-1
        api_key: good-key
        max_concurrency: 1
"#,
        r#"  m-main:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
"#,
        "",
        "m-main",
    );
    std::fs::write(&cfg_path, cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("agents-missing"))
        .with_localappdata(localappdata.clone())
        .with_appdata(tmp.path().join("roaming"))
        .with_state_path(tmp.path().join("state/agents.json"));

    let cards = runtime.cards();
    assert!(cards.iter().any(|c| c.id == "claude-code"));
    assert!(cards.iter().any(|c| c.id == "codex"));
    assert!(cards.iter().any(|c| c.id == "claude-desktop"));
    assert!(cards.iter().any(|c| c.id == "antigravity"));
    assert!(cards.iter().all(|c| !c.enabled));

    // Claude Code：注入并保留旧字段；官方模型保持可见，聚合池模型以 tb-claude-<slug>[1m] 发布
    runtime.enable(&cfg, "claude-code", None).unwrap();
    let claude_text = std::fs::read_to_string(home.join(".claude/settings.json")).unwrap();
    let claude: Value = serde_json::from_str(&claude_text).unwrap();
    assert_eq!(claude["env"]["ANTHROPIC_BASE_URL"], "http://127.0.0.1:0");
    assert_eq!(claude["env"]["ANTHROPIC_AUTH_TOKEN"], "test-key");
    assert_eq!(claude["env"]["CLAUDE_CODE_SUBAGENT_MODEL"], "tb-claude-m-main[1m]");
    assert_eq!(claude["env"]["CLAUDE_CODE_SUBAGENT_MODEL_FORCE"], "1");
    assert_eq!(claude["env"]["CLAUDE_CODE_AUTO_MODE_SERVER"], "0");
    assert!(claude["env"].get("ANTHROPIC_MODEL").is_none(), "{claude}");
    for key in [
        "ANTHROPIC_DEFAULT_HAIKU_MODEL",
        "ANTHROPIC_DEFAULT_SONNET_MODEL",
        "ANTHROPIC_DEFAULT_OPUS_MODEL",
        "ANTHROPIC_DEFAULT_FABLE_MODEL",
        "ANTHROPIC_SMALL_FAST_MODEL",
    ] {
        assert_eq!(claude["env"][key], "tb-claude-m-main[1m]", "{key} in {claude}");
    }
    assert!(claude["env"].get("ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME").is_none(), "{claude}");
    assert_eq!(claude["modelPicker"]["replaceBuiltInOptions"], false);
    let picker_opts = claude["modelPicker"]["options"].as_array().unwrap();
    assert_eq!(picker_opts.len(), 1, "{claude}");
    assert_eq!(picker_opts[0]["model"], "tb-claude-m-main[1m]");
    assert_eq!(picker_opts[0]["label"], "m-main（go）");
    assert_eq!(picker_opts[0]["description"], "go · upstream-ok · 1M");
    assert_eq!(picker_opts[0]["behavesAs"], "claude-sonnet-5-5");
    assert_eq!(claude["env"]["KEEP"], "1");
    assert_eq!(claude["permissions"]["allow"][0], "Read");
    assert!(home.join(".claude.json").is_file());
    assert!(runtime.cards().iter().find(|c| c.id == "claude-code").unwrap().enabled);

    // 重复启用保持幂等并更新新字段
    runtime.enable(&cfg, "claude-code", Some("m-main")).unwrap();
    let claude_again: Value =
        serde_json::from_str(&std::fs::read_to_string(home.join(".claude/settings.json")).unwrap()).unwrap();
    assert_eq!(claude_again["env"]["CLAUDE_CODE_SUBAGENT_MODEL"], "tb-claude-m-main[1m]");
    assert!(claude_again["env"].get("ANTHROPIC_MODEL").is_none(), "{claude_again}");

    // Codex：整体代理；主模型保持 ChatGPT 官方登录（openai_base_url 指向本机网关），池内模型发布到目录
    runtime.enable(&cfg, "codex", None).unwrap();
    let codex_text = std::fs::read_to_string(home.join(".codex/config.toml")).unwrap();
    assert!(codex_text.contains("openai_base_url = \"http://127.0.0.1:0/v1\""), "{codex_text}");
    assert!(codex_text.contains("model_catalog_json ="), "{codex_text}");
    assert!(codex_text.contains("tierbend-model-catalog.json"), "{codex_text}");
    assert!(codex_text.contains("default_subagent_model = \"m-main\""), "{codex_text}");
    assert!(!codex_text.contains("model_provider ="), "{codex_text}");
    assert!(codex_text.contains("approval_policy"), "{codex_text}");
    let codex_catalog: Value = serde_json::from_str(
        &std::fs::read_to_string(home.join(".codex/tierbend-model-catalog.json")).unwrap(),
    )
    .unwrap();
    let catalog_models = codex_catalog["models"].as_array().unwrap();
    assert_eq!(catalog_models[0]["slug"], "m-main");
    assert_eq!(catalog_models[0]["context_window"], 1_000_000);
    assert_eq!(catalog_models[0]["multi_agent_version"], "v1");

    // 关闭：恢复原文件、删除新增文件
    runtime.disable("claude-code").unwrap();
    let restored_claude = std::fs::read_to_string(home.join(".claude/settings.json")).unwrap();
    assert_eq!(
        restored_claude,
        r#"{"permissions":{"allow":["Read"]},"env":{"KEEP":"1"}}"#
    );
    assert!(!home.join(".claude.json").exists());
    runtime.disable("codex").unwrap();
    let restored_codex = std::fs::read_to_string(home.join(".codex/config.toml")).unwrap();
    assert_eq!(restored_codex, "approval_policy = \"on-request\"\n");
    assert!(!home.join(".codex/tierbend-model-catalog.json").exists());

    // Claude Desktop：profile + _meta 追加 + deploymentMode，关闭后恢复
    runtime.enable(&cfg, "claude-desktop", None).unwrap();
    let desktop_profile = format!(
        "Claude-3p/configLibrary/{}.json",
        tierbend::agents::CLAUDE_DESKTOP_PROFILE_ID
    );
    let profile: Value = serde_json::from_str(
        &std::fs::read_to_string(localappdata.join(&desktop_profile)).unwrap(),
    )
    .unwrap();
    assert_eq!(profile["inferenceProvider"], "gateway");
    assert_eq!(profile["inferenceGatewayBaseUrl"], "http://127.0.0.1:0");
    assert_eq!(profile["inferenceGatewayApiKey"], "test-key");
    let inference_models = profile["inferenceModels"].as_array().expect("desktop inferenceModels");
    // 官方 6 个模型在前（第一项即主模型），池模型随后
    assert_eq!(inference_models.len(), 7, "{profile}");
    let official = [
        "claude-opus-5-6",
        "claude-opus-5-5",
        "claude-sonnet-5-6",
        "claude-sonnet-5-5",
        "claude-fable-5-2",
        "claude-haiku-5-5",
    ];
    for (i, id) in official.iter().enumerate() {
        assert_eq!(inference_models[i]["name"], *id, "{profile}");
        assert_eq!(inference_models[i]["supports1m"], true);
        assert_eq!(inference_models[i]["prefer1m"], true);
        assert!(inference_models[i].get("labelOverride").is_none(), "{profile}");
    }
    assert_eq!(
        inference_models[6]["name"],
        tierbend::agents::claude_desktop_agg_id("m-main")
    );
    assert_eq!(inference_models[6]["labelOverride"], "go / m-main");
    assert_eq!(inference_models[6]["supports1m"], true);
    assert_eq!(inference_models[6]["prefer1m"], true);
    for m in inference_models {
        assert!(m.is_object(), "inferenceModels entries must be objects: {m}");
    }
    let meta: Value = serde_json::from_str(
        &std::fs::read_to_string(localappdata.join("Claude-3p/configLibrary/_meta.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(meta["appliedId"], tierbend::agents::CLAUDE_DESKTOP_PROFILE_ID);
    let entries = meta["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries
        .iter()
        .any(|e| e["id"] == tierbend::agents::CLAUDE_DESKTOP_PROFILE_ID));
    let desktop_cfg: Value = serde_json::from_str(
        &std::fs::read_to_string(localappdata.join("Claude-3p/claude_desktop_config.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(desktop_cfg["deploymentMode"], "3p");
    assert_eq!(desktop_cfg["keep"], true);
    assert!(localappdata.join("Claude/claude_desktop_config.json").is_file());
    runtime.disable("claude-desktop").unwrap();
    assert_eq!(
        std::fs::read_to_string(localappdata.join("Claude-3p/configLibrary/_meta.json")).unwrap(),
        r#"{"appliedId":"other","entries":[{"id":"other","name":"Other"}]}"#
    );
    assert_eq!(
        std::fs::read_to_string(localappdata.join("Claude-3p/claude_desktop_config.json")).unwrap(),
        r#"{"deploymentMode":"1p","keep":true}"#
    );
    assert!(!localappdata.join(&desktop_profile).exists());
    assert!(!localappdata.join("Claude-3p/configLibrary/tierbend.json").exists());
    assert!(!localappdata.join("Claude/claude_desktop_config.json").exists());

    // Antigravity：gateway 注入与恢复
    runtime.enable(&cfg, "antigravity", None).unwrap();
    let agy: Value = serde_json::from_str(
        &std::fs::read_to_string(home.join(".gemini/config/config.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(agy["gateway"]["enabled"], true);
    assert_eq!(agy["gateway"]["url"], "http://127.0.0.1:0");
    assert_eq!(agy["gateway"]["apiKey"], "test-key");
    assert_eq!(agy["gateway"]["wireProtocol"], "openai");
    assert_eq!(agy["models"]["defaultModelId"], "m-main");
    let agy_models = agy["models"]["list"].as_array().unwrap();
    assert!(agy_models.iter().any(|m| m["modelId"] == "m-main"));
    assert!(agy_models.iter().all(|m| m["maxTokens"] == 1_000_000 && m["maxOutputTokens"] == 1_000_000), "{agy}");
    assert_eq!(agy["keep"], 1);
    runtime.disable("antigravity").unwrap();
    assert_eq!(
        std::fs::read_to_string(home.join(".gemini/config/config.json")).unwrap(),
        r#"{"keep":1}"#
    );
    assert!(runtime.cards().iter().all(|c| !c.enabled));
}

#[test]
fn agent_preview_confirm_conflict_and_force_restore() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    let settings = home.join(".claude/settings.json");
    std::fs::write(&settings, r#"{"env":{"KEEP":"1"}}"#).unwrap();
    let cfg_path = tmp.path().join("config.yaml");
    let cfg_yaml = base_cfg(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:1/v1
    auth: bearer
    accounts:
      - name: Go-1
        api_key: good-key
        max_concurrency: 1
"#,
        r#"  m-main:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
  m-alt:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
"#,
        "",
        "m-main",
    );
    std::fs::write(&cfg_path, cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("agents-missing"))
        .with_localappdata(tmp.path().join("localappdata"))
        .with_appdata(tmp.path().join("roaming"))
        .with_state_path(tmp.path().join("state/agents.json"));

    // 预览不写文件，diff 中的真实 key 被脱敏
    let preview = runtime.preview(&cfg, "claude-code", None).unwrap();
    assert_eq!(preview["dry_run"], true);
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), r#"{"env":{"KEEP":"1"}}"#);
    let files = preview["files"].as_array().unwrap();
    let settings_file = files.iter().find(|f| f["path"].as_str().unwrap().ends_with("settings.json")).unwrap();
    assert_eq!(settings_file["action"], "modify");
    let diff = settings_file["diff"].as_str().unwrap();
    assert!(!diff.contains("test-key"), "api key must be masked in diff: {diff}");
    assert!(diff.contains("ANTHROPIC_BASE_URL"), "{diff}");

    // 每客户端模型选择：指定 m-alt 写入，显式空串清除回退默认 m-main
    let preview_alt = runtime.preview(&cfg, "claude-code", Some("m-alt")).unwrap();
    assert_eq!(preview_alt["model_selection"], "m-alt");
    assert_eq!(preview_alt["default_model"], "m-alt");
    runtime.enable(&cfg, "claude-code", Some("m-alt")).unwrap();
    let injected_alt: Value = serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(injected_alt["env"]["CLAUDE_CODE_SUBAGENT_MODEL"], "tb-claude-m-alt[1m]");
    assert_eq!(injected_alt["env"]["CLAUDE_CODE_SUBAGENT_MODEL_FORCE"], "1");
    assert!(injected_alt["env"].get("ANTHROPIC_MODEL").is_none(), "{injected_alt}");
    assert_eq!(injected_alt["modelPicker"]["options"][0]["model"], "tb-claude-m-alt[1m]");
    let card = runtime.cards().into_iter().find(|c| c.id == "claude-code").unwrap();
    assert_eq!(card.model.as_deref(), Some("m-alt"));
    runtime.enable(&cfg, "claude-code", Some("")).unwrap();
    let injected_default: Value = serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(injected_default["env"]["CLAUDE_CODE_SUBAGENT_MODEL"], "tb-claude-m-main[1m]");
    assert!(injected_default["env"].get("ANTHROPIC_MODEL").is_none(), "{injected_default}");
    assert_eq!(injected_default["modelPicker"]["options"][0]["model"], "tb-claude-m-main[1m]");
    assert_eq!(runtime.cards().into_iter().find(|c| c.id == "claude-code").unwrap().model, None);
    assert!(runtime.enable(&cfg, "claude-code", Some("no-such-route")).is_err());

    // 确认写入后可读回
    runtime.enable(&cfg, "claude-code", None).unwrap();
    let injected = std::fs::read_to_string(&settings).unwrap();
    assert!(injected.contains("ANTHROPIC_BASE_URL"));

    // 用户接入后又改了文件：直接停用被拒绝，不覆盖用户修改
    let user_edited = injected.replace("\"KEEP\": \"1\"", "\"KEEP\": \"2\"");
    assert_ne!(user_edited, injected, "test must actually modify the injected file: {injected}");
    std::fs::write(&settings, &user_edited).unwrap();
    let err = runtime.disable("claude-code").expect_err("conflict must block restore");
    assert!(err.contains("修改"), "{err}");
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), user_edited);

    // 停用预览报告冲突
    let dp = runtime.preview_disable("claude-code");
    assert!(dp["conflicts"].as_array().unwrap().iter().any(|p| p.as_str().unwrap().ends_with("settings.json")));

    // 强制恢复才写回原始快照
    runtime.disable_with("claude-code", true).unwrap();
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), r#"{"env":{"KEEP":"1"}}"#);
}

#[test]
fn codex_agent_injects_model_catalog_and_default_subagent() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let codex_dir = home.join(".codex");
    std::fs::create_dir_all(&codex_dir).unwrap();
    std::fs::write(
        codex_dir.join("models_cache.json"),
        r#"{"models":[{
            "slug":"gpt-6.3-astra","display_name":"GPT-6.3-Astra","description":"official","visibility":"list",
            "supported_in_api":true,"priority":1,"context_window":272000,"max_context_window":872000,
            "default_reasoning_level":"low","supported_reasoning_levels":[{"effort":"low","description":"low"}],
            "base_instructions":"You are Codex.","shell_type":"shell_command","multi_agent_version":"v2",
            "truncation_policy":{"limit":10000,"mode":"bytes"},"input_modalities":["text"],
            "additional_speed_tiers":[],"service_tiers":[],"availability_nux":null,"upgrade":null,
            "default_reasoning_summary":"none","support_verbosity":false,"experimental_supported_tools":[],
            "supports_reasoning_summaries":true,"supports_parallel_tool_calls":true
        }]}"#,
    )
    .unwrap();
    let config = codex_dir.join("config.toml");
    let original = "approval_policy = \"on-request\"
model = \"gpt-6.3-astra\"
model_provider = \"tierbend\"

[model_providers.tierbend]
name = \"Tierbend\"
base_url = \"http://127.0.0.1:1/v1\"
experimental_bearer_token = \"old\"

[agents]
max_threads = 4
default_subagent_model = \"old-model\"

[features]
multi_agent_v2 = true
respect_system_proxy = true
";
    std::fs::write(&config, original).unwrap();
    let cfg_path = tmp.path().join("config.yaml");
    let cfg_yaml = base_cfg(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:1/v1
    auth: bearer
    accounts:
      - name: Go-1
        api_key: good-key
        max_concurrency: 1
"#,
        r#"  m-main:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
  m-alt:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
"#,
        "",
        "m-main",
    );
    std::fs::write(&cfg_path, cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("agents-missing"))
        .with_state_path(tmp.path().join("state/agents.json"));

    // 预览包含 config.toml 与模型目录两个目标，且不写盘
    let preview = runtime.preview(&cfg, "codex", None).unwrap();
    let files = preview["files"].as_array().unwrap();
    assert_eq!(files.len(), 2, "{preview}");
    assert!(files.iter().any(|f| f["path"].as_str().unwrap().ends_with("tierbend-model-catalog.json") && f["action"] == "create"));
    assert!(files.iter().any(|f| f["path"].as_str().unwrap().ends_with("config.toml") && f["action"] == "modify"));
    assert_eq!(std::fs::read_to_string(&config).unwrap(), original, "preview must not write");
    assert!(!codex_dir.join("tierbend-model-catalog.json").exists(), "preview must not write catalog");
    assert_eq!(preview["context_window"], 1_000_000);

    // 启用：清理旧的 model_provider / model_providers.tierbend / multi_agent_v2；主模型保留官方，子智能体用 m-alt
    runtime.enable(&cfg, "codex", Some("m-alt")).unwrap();
    let injected = std::fs::read_to_string(&config).unwrap();
    assert!(injected.contains("model = \"gpt-6.3-astra\""), "{injected}");
    assert!(!injected.contains("model_provider"), "{injected}");
    assert!(!injected.contains("[model_providers"), "{injected}");
    assert!(injected.contains("openai_base_url = \"http://127.0.0.1:0/v1\""), "{injected}");
    assert!(injected.contains("model_catalog_json =") && injected.contains("tierbend-model-catalog.json"), "{injected}");
    assert!(injected.contains("default_subagent_model = \"m-alt\""), "{injected}");
    assert!(injected.contains("max_threads = 4"), "existing [agents] keys must be preserved: {injected}");
    assert!(!injected.contains("multi_agent_v2"), "v2 feature overrides classic subagent catalog rows: {injected}");
    assert!(injected.contains("respect_system_proxy = true"), "other feature flags must be preserved: {injected}");
    assert!(injected.contains("approval_policy = \"on-request\""), "{injected}");
    let catalog: Value = serde_json::from_str(
        &std::fs::read_to_string(codex_dir.join("tierbend-model-catalog.json")).unwrap(),
    )
    .unwrap();
    let models = catalog["models"].as_array().unwrap();
    let slugs: Vec<&str> = models.iter().map(|m| m["slug"].as_str().unwrap()).collect();
    assert_eq!(slugs, vec!["gpt-6.3-astra", "m-alt", "m-main"]);
    assert_eq!(models[0]["display_name"], "GPT-6.3-Astra");
    assert_eq!(models[0]["multi_agent_version"], "v1", "cross-provider subagents need classic tools");
    assert_eq!(models[0]["priority"], 1);
    for m in models {
        assert_eq!(m["visibility"], "list");
        assert_eq!(m["supported_in_api"], true);
        assert!(m["base_instructions"].as_str().is_some_and(|v| !v.is_empty()));
        assert_eq!(m["supports_reasoning_summaries"], true);
        assert!(m["supports_parallel_tool_calls"].is_boolean());
        assert_eq!(m["multi_agent_version"], "v1");
    }
    let pool_main = models.iter().find(|m| m["slug"] == "m-main").unwrap();
    assert_eq!(pool_main["context_window"], 1_000_000);
    assert_eq!(pool_main["max_context_window"], 1_000_000);
    // 未声明档位时保留兼容档位 low/high/max
    let default_levels: Vec<&str> = pool_main["supported_reasoning_levels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["effort"].as_str().unwrap())
        .collect();
    assert_eq!(default_levels, vec!["low", "high", "max"]);

    // 再次预览为无变化
    let again = runtime.preview(&cfg, "codex", Some("m-alt")).unwrap();
    assert!(
        again["files"].as_array().unwrap().iter().all(|f| f["action"] == "noop"),
        "{again}"
    );

    // 停用恢复原始配置并删除生成的目录文件
    runtime.disable_with("codex", true).unwrap();
    assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
    assert!(!codex_dir.join("tierbend-model-catalog.json").exists());
}

#[tokio::test]
async fn codex_catalog_follows_provider_native_reasoning_levels() {
    let fake = start_fake().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    let providers = format!(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:{fake}/go/v1
    auth: bearer
    supports_reasoning_effort: true
    reasoning_effort_levels: [low, high, max]
    accounts:
      - name: Go-1
        api_key: good-key-1
        max_concurrency: 2
  - name: ds
    wire: chat
    base_url: http://127.0.0.1:{fake}/ds/v1
    auth: bearer
    supports_reasoning_effort: false
    accounts:
      - name: DS-1
        api_key: good-key-2
        max_concurrency: 2
"#
    );
    let routes = r#"  deepseek:
    - {provider: go, upstream_model: deepseek-v4.1-flash, priority: 1}
  m-glotm:
    - {provider: ds, upstream_model: glm-4.6, priority: 1}
"#;
    let cfg_yaml = base_cfg(&providers, routes, "", "deepseek");
    let cfg_path = tmp.path().join("config.yaml");
    std::fs::write(&cfg_path, &cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("agents-missing"))
        .with_state_path(tmp.path().join("state/agents.json"));
    runtime.enable(&cfg, "codex", None).unwrap();
    let catalog: Value = serde_json::from_str(
        &std::fs::read_to_string(home.join(".codex/tierbend-model-catalog.json")).unwrap(),
    )
    .unwrap();
    let models = catalog["models"].as_array().unwrap();
    let deepseek = models.iter().find(|m| m["slug"] == "deepseek").unwrap();
    let levels: Vec<&str> = deepseek["supported_reasoning_levels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["effort"].as_str().unwrap())
        .collect();
    assert_eq!(levels, vec!["low", "high", "max"]);
    assert_eq!(deepseek["default_reasoning_level"], "high");
    // 未声明原生档位的模型保留兼容档位 low/high/max
    let glm = models.iter().find(|m| m["slug"] == "m-glotm").unwrap();
    let glm_levels: Vec<&str> = glm["supported_reasoning_levels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["effort"].as_str().unwrap())
        .collect();
    assert_eq!(glm_levels, vec!["low", "high", "max"]);
}

#[tokio::test]
async fn claude_desktop_safe_model_id_and_count_tokens() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    // 聚合模型 id（Claude Code 形态，带 [1m]）在 /v1/messages 走池内调度并还原为池别名
    let agg_id = tierbend::agents::claude_code_agg_model_id("m-resp");
    assert_eq!(agg_id, "tb-claude-m-resp[1m]");

    let resp = http()
        .post(url(&proxy, "/v1/messages"))
        .bearer_auth("test-key")
        .header("anthropic-version", "2023-06-01")
        .json(&json!({
            "model": agg_id,
            "max_tokens": 64,
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["type"], "message");
    assert_eq!(body["model"], "m-resp");
    assert_eq!(body["content"][0]["text"], "hello");

    // Desktop 聚合 id 同样走池（隐藏关系的 FNV-1a hash）
    let desktop_id = tierbend::agents::claude_desktop_agg_id("m-chat");
    assert!(desktop_id.starts_with("claude-fable-tb-"));
    let resp = http()
        .post(url(&proxy, "/v1/messages"))
        .bearer_auth("test-key")
        .json(&json!({
            "model": desktop_id,
            "max_tokens": 64,
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["type"], "message");
    assert_eq!(body["content"][0]["text"], "hello-chat");

    let resp = http()
        .post(url(&proxy, "/v1/messages/count_tokens"))
        .bearer_auth("test-key")
        .json(&json!({
            "model": "m-resp",
            "system": "You are helpful.",
            "messages": [{"role": "user", "content": "hello world"}],
            "tools": [{"name": "read", "description": "read a file", "input_schema": {"type": "object"}}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let counted: Value = resp.json().await.unwrap();
    assert!(counted["input_tokens"].as_u64().unwrap() > 0, "{counted}");
}

#[tokio::test]
async fn agent_config_api_haiku_context_and_codex_catalog() {
    let fake = start_fake().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let localappdata = tmp.path().join("local");
    let cfg_path = tmp.path().join("config.yaml");
    let cfg_yaml = format!(
        "{}aggregations:\n  cheap:\n    name: 便宜模型\n    providers: [ds]\n",
        base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp")
    );
    std::fs::write(&cfg_path, cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("missing"))
        .with_localappdata(localappdata.clone())
        .with_appdata(tmp.path().join("roaming"))
        .with_state_path(tmp.path().join("state/agents.json"));
    let proxy = spawn_proxy_with_agents(std::fs::read_to_string(&cfg_path).unwrap().as_str(), runtime).await;
    let admin = http();

    let listed: Value = admin
        .get(url(&proxy, "/api/agents"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    // 已接入 Agent 置顶；未接入时按固定顺序，动态 Claude 官方模型名随接口返回。
    let initial_ids: Vec<&str> = listed["agents"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["id"].as_str())
        .collect();
    assert_eq!(initial_ids[0], "claude-code");
    assert_eq!(initial_ids[1], "claude-desktop");
    assert_eq!(
        listed["claude_official_models"]["sonnet"]["code"],
        "claude-sonnet-5-5[1m]"
    );
    assert_eq!(
        listed["claude_official_models"]["sonnet"]["desktop"],
        "claude-sonnet-5"
    );
    let cc = listed["agents"].as_array().unwrap().iter().find(|a| a["id"] == "claude-code").unwrap();
    assert_eq!(cc["config_fields"], serde_json::json!([]));
    assert!(cc["haiku_model"].is_null());
    assert!(cc["sonnet_model"].is_null());
    assert!(cc["opus_model"].is_null());
    assert!(cc["fable_model"].is_null());
    let desktop = listed["agents"].as_array().unwrap().iter().find(|a| a["id"] == "claude-desktop").unwrap();
    assert_eq!(desktop["config_fields"], serde_json::json!([]));
    let codex = listed["agents"].as_array().unwrap().iter().find(|a| a["id"] == "codex").unwrap();
    assert_eq!(codex["config_fields"], serde_json::json!(["context_window"]));
    assert_eq!(codex["context_window"], 1_000_000);
    let agy = listed["agents"].as_array().unwrap().iter().find(|a| a["id"] == "antigravity").unwrap();
    assert_eq!(agy["config_fields"], serde_json::json!(["context_window"]));
    assert_eq!(agy["context_window"], 1_000_000);

    // Claude Code：配置模型（子 Agent 默认）必须在当前聚合内；保存后写入子 Agent 环境变量
    let resp = admin
        .put(url(&proxy, "/api/agents/claude-code/config"))
        .json(&json!({"aggregation": "all", "model": "m-resp"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let bad = admin
        .put(url(&proxy, "/api/agents/claude-code/config"))
        .json(&json!({"aggregation": "all", "model": "no-such"}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);
    let resp = admin
        .post(url(&proxy, "/api/agents/claude-code/enable"))
        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let cc_json: Value = serde_json::from_str(
        &std::fs::read_to_string(home.join(".claude/settings.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(cc_json["env"]["CLAUDE_CODE_SUBAGENT_MODEL"], "tb-claude-m-resp[1m]");
    assert_eq!(cc_json["env"]["CLAUDE_CODE_SUBAGENT_MODEL_FORCE"], "1");
    assert!(cc_json["env"].get("ANTHROPIC_MODEL").is_none(), "{cc_json}");
    for key in [
        "ANTHROPIC_DEFAULT_HAIKU_MODEL",
        "ANTHROPIC_DEFAULT_SONNET_MODEL",
        "ANTHROPIC_DEFAULT_OPUS_MODEL",
        "ANTHROPIC_DEFAULT_FABLE_MODEL",
        "ANTHROPIC_SMALL_FAST_MODEL",
    ] {
        assert_eq!(cc_json["env"][key], "tb-claude-m-resp[1m]", "{key} in {cc_json}");
    }
    assert!(cc_json["env"].get("ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME").is_none(), "{cc_json}");
    assert_eq!(cc_json["modelPicker"]["replaceBuiltInOptions"], false);
    let picker = cc_json["modelPicker"]["options"].as_array().unwrap();
    assert_eq!(picker.len(), 2, "{cc_json}");
    assert_eq!(picker[0]["model"], "tb-claude-m-resp[1m]");
    assert_eq!(picker[0]["label"], "m-resp（go）");
    assert_eq!(picker[0]["description"], "go · upstream-ok · 1M");
    assert_eq!(picker[0]["behavesAs"], "claude-sonnet-5-5");
    assert_eq!(picker[1]["model"], "tb-claude-m-chat[1m]");
    assert_eq!(picker[1]["label"], "m-chat（ds）");
    let listed: Value = admin
        .get(url(&proxy, "/api/agents"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let cc2 = listed["agents"].as_array().unwrap().iter().find(|a| a["id"] == "claude-code").unwrap();
    assert_eq!(cc2["model"], "m-resp");
    assert_eq!(cc2["enabled"], true);

    // 已接入的 Claude Code 置顶到第一位（其余保持固定顺序）
    let ordered: Value = admin
        .get(url(&proxy, "/api/agents"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ordered_ids: Vec<&str> = ordered["agents"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["id"].as_str())
        .collect();
    assert_eq!(ordered_ids[0], "claude-code", "{ordered_ids:?}");
    assert!(ordered_ids.contains(&"codex"));

    // Antigravity：上下文上限可手动指定，输出上限固定 1M
    let resp = admin
        .put(url(&proxy, "/api/agents/antigravity/config"))
        .json(&json!({"aggregation": "all", "model": "m-chat", "context_window": 200000}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let bad = admin
        .put(url(&proxy, "/api/agents/antigravity/config"))
        .json(&json!({"aggregation": "all", "model": "m-chat", "context_window": 512}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);
    let resp = admin
        .post(url(&proxy, "/api/agents/antigravity/enable"))
        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let agy_json: Value = serde_json::from_str(
        &std::fs::read_to_string(home.join(".gemini/config/config.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(agy_json["models"]["defaultModelId"], "m-chat");
    let agy_models = agy_json["models"]["list"].as_array().unwrap();
    assert_eq!(agy_models.len(), 2);
    for m in agy_models {
        assert_eq!(m["maxTokens"], 200000, "{m}");
        assert_eq!(m["maxOutputTokens"], 1_000_000, "{m}");
    }

    // Codex：context_window 写入池内模型目录条目；配置为整体代理（openai_base_url + model_catalog_json）
    let resp = admin
        .put(url(&proxy, "/api/agents/codex/config"))
        .json(&json!({"aggregation": "cheap", "model": "m-chat", "context_window": 300000}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let resp = admin
        .post(url(&proxy, "/api/agents/codex/enable"))
        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let codex_toml = std::fs::read_to_string(home.join(".codex/config.toml")).unwrap();
    assert!(codex_toml.contains("openai_base_url = \"http://127.0.0.1:0/agg/cheap/v1\""), "{codex_toml}");
    assert!(codex_toml.contains("model_catalog_json =") && codex_toml.contains("tierbend-model-catalog.json"), "{codex_toml}");
    assert!(codex_toml.contains("default_subagent_model = \"m-chat\""), "{codex_toml}");
    assert!(!codex_toml.contains("model_provider ="), "{codex_toml}");
    assert!(!codex_toml.contains("model_providers"), "{codex_toml}");
    let catalog: Value = serde_json::from_str(
        &std::fs::read_to_string(home.join(".codex/tierbend-model-catalog.json")).unwrap(),
    )
    .unwrap();
    let models = catalog["models"].as_array().unwrap();
    assert_eq!(models.len(), 1, "{catalog}");
    assert_eq!(models[0]["slug"], "m-chat");
    assert_eq!(models[0]["context_window"], 300000);
    assert_eq!(models[0]["max_context_window"], 300000);
    assert_eq!(models[0]["multi_agent_version"], "v1");
}

#[tokio::test]
async fn claude_native_model_slot_mappings_code_and_desktop() {
    let fake = start_fake().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let localappdata = tmp.path().join("local");
    let cfg_path = tmp.path().join("config.yaml");
    let cfg_yaml = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    std::fs::write(&cfg_path, &cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("missing"))
        .with_localappdata(localappdata.clone())
        .with_appdata(tmp.path().join("roaming"))
        .with_state_path(tmp.path().join("state/agents.json"));
    let proxy = spawn_proxy_with_agents(&cfg_yaml, runtime).await;
    let admin = http();

    // Claude Code：模型即子 Agent 默认模型；官方模型保持可见，聚合池模型以 tb-claude-*[1m] 追加
    let resp = admin
        .put(url(&proxy, "/api/agents/claude-code/config"))
        .json(&json!({"aggregation": "all", "model": "m-chat"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let resp = admin
        .post(url(&proxy, "/api/agents/claude-code/enable"))
        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let cc: Value = serde_json::from_str(
        &std::fs::read_to_string(home.join(".claude/settings.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(cc["env"]["CLAUDE_CODE_SUBAGENT_MODEL"], "tb-claude-m-chat[1m]");
    assert_eq!(cc["env"]["CLAUDE_CODE_SUBAGENT_MODEL_FORCE"], "1");
    for key in [
        "ANTHROPIC_MODEL",
        "ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME",
    ] {
        assert!(cc["env"].get(key).is_none(), "{key} in {cc}");
    }
    for key in [
        "ANTHROPIC_DEFAULT_HAIKU_MODEL",
        "ANTHROPIC_DEFAULT_SONNET_MODEL",
        "ANTHROPIC_DEFAULT_OPUS_MODEL",
        "ANTHROPIC_DEFAULT_FABLE_MODEL",
        "ANTHROPIC_SMALL_FAST_MODEL",
    ] {
        assert_eq!(cc["env"][key], "tb-claude-m-chat[1m]", "{key} in {cc}");
    }
    assert_eq!(cc["modelPicker"]["replaceBuiltInOptions"], false);
    let picker = cc["modelPicker"]["options"].as_array().unwrap();
    assert_eq!(picker.len(), 2, "{cc}");
    assert_eq!(picker[0]["model"], "tb-claude-m-chat[1m]");
    assert_eq!(picker[0]["label"], "m-chat（ds）");
    assert_eq!(picker[0]["description"], "ds · upstream-chat · 1M");
    assert_eq!(picker[0]["behavesAs"], "claude-sonnet-5-5");
    assert_eq!(picker[1]["model"], "tb-claude-m-resp[1m]");
    assert_eq!(picker[1]["label"], "m-resp（go）");

    // Claude Desktop：官方 6 项在前 + 池模型 claude-fable-tb-<6位>，profile 文件名 / _meta 仍为 UUID
    let resp = admin
        .post(url(&proxy, "/api/agents/claude-desktop/enable"))
        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let desktop_profile = format!(
        "Claude-3p/configLibrary/{}.json",
        tierbend::agents::CLAUDE_DESKTOP_PROFILE_ID
    );
    let profile: Value = serde_json::from_str(
        &std::fs::read_to_string(localappdata.join(&desktop_profile)).unwrap(),
    )
    .unwrap();
    let models = profile["inferenceModels"].as_array().unwrap();
    assert_eq!(models.len(), 8, "{profile}");
    assert_eq!(models[0]["name"], "claude-opus-5-6");
    assert_eq!(models[5]["name"], "claude-haiku-5-5");
    let resp_id = tierbend::agents::claude_desktop_agg_id("m-resp");
    let chat_id = tierbend::agents::claude_desktop_agg_id("m-chat");
    for id in [&resp_id, &chat_id] {
        assert!(id.starts_with("claude-fable-tb-"), "{id}");
        let digits = &id["claude-fable-tb-".len()..];
        assert_eq!(digits.len(), 6);
        assert!(digits.chars().all(|c| c.is_ascii_digit()), "{id}");
    }
    let default_entry = models.iter().find(|m| m["name"] == resp_id.as_str()).unwrap();
    assert_eq!(default_entry["labelOverride"], "go / m-resp");
    assert_eq!(default_entry["supports1m"], true);
    assert_eq!(default_entry["prefer1m"], true);
    let chat_entry = models.iter().find(|m| m["name"] == chat_id.as_str()).unwrap();
    assert_eq!(chat_entry["labelOverride"], "ds / m-chat");
    assert_eq!(chat_entry["supports1m"], true);
    assert_eq!(chat_entry["prefer1m"], true);
    // 默认池模型排第一
    assert_eq!(models[6]["name"], resp_id.as_str());

    // 两个池模型 id 均可被 /v1/messages 解析回对应池内模型
    for (id, expect_model) in [(&resp_id, "m-resp"), (&chat_id, "m-chat")] {
        let resp = admin
            .post(url(&proxy, "/v1/messages"))
            .bearer_auth("test-key")
            .header("anthropic-version", "2023-06-01")
            .json(&json!({
                "model": id,
                "max_tokens": 64,
                "messages": [{"role": "user", "content": "hi"}]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "id={id}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["model"], expect_model, "id={id} body={body}");
    }
    // 伪造的 Desktop 聚合 id 返回 400，不回落
    let resp = admin
        .post(url(&proxy, "/v1/messages"))
        .bearer_auth("test-key")
        .json(&json!({"model": "claude-fable-tb-999999", "max_tokens": 64, "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["type"], "invalid_request_error");
    // 官方模型名在无凭据（临时 HOME 无 .claude/.credentials.json）时 401，不回落池子
    for id in ["claude-sonnet-5-5", "anthropic/claude-opus-5-6", "claude-sonnet-5-5[1m]"] {
        let resp = admin
            .post(url(&proxy, "/v1/messages"))
            .bearer_auth("test-key")
            .header("anthropic-version", "2023-06-01")
            .json(&json!({"model": id, "max_tokens": 64, "messages": [{"role": "user", "content": "hi"}]}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 401, "id={id}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["error"]["type"], "authentication_error", "id={id} body={body}");
    }
}

#[tokio::test]
async fn claude_slots_default_only_haiku_and_official_option() {
    let fake = start_fake().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let localappdata = tmp.path().join("local");
    let cfg_path = tmp.path().join("config.yaml");
    let cfg_yaml = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    std::fs::write(&cfg_path, &cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("missing"))
        .with_localappdata(localappdata.clone())
        .with_appdata(tmp.path().join("roaming"))
        .with_state_path(tmp.path().join("state/agents.json"));
    let proxy = spawn_proxy_with_agents(&cfg_yaml, runtime).await;
    let admin = http();

    // Claude Code 默认：子 Agent 默认模型指向聚合默认模型 tb-claude-*[1m]
    let resp = admin
        .post(url(&proxy, "/api/agents/claude-code/enable"))
        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let cc: Value = serde_json::from_str(
        &std::fs::read_to_string(home.join(".claude/settings.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(cc["env"]["CLAUDE_CODE_SUBAGENT_MODEL"], "tb-claude-m-resp[1m]");
    assert_eq!(cc["env"]["CLAUDE_CODE_SUBAGENT_MODEL_FORCE"], "1");
    for key in [
        "ANTHROPIC_MODEL",
        "ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME",
    ] {
        assert!(cc["env"].get(key).is_none(), "{key} in {cc}");
    }
    for key in [
        "ANTHROPIC_DEFAULT_HAIKU_MODEL",
        "ANTHROPIC_DEFAULT_SONNET_MODEL",
        "ANTHROPIC_DEFAULT_OPUS_MODEL",
        "ANTHROPIC_DEFAULT_FABLE_MODEL",
        "ANTHROPIC_SMALL_FAST_MODEL",
    ] {
        assert_eq!(cc["env"][key], "tb-claude-m-resp[1m]", "{key} in {cc}");
    }
    assert_eq!(cc["modelPicker"]["replaceBuiltInOptions"], false);
    let picker = cc["modelPicker"]["options"].as_array().unwrap();
    assert_eq!(picker.len(), 2, "{cc}");
    assert_eq!(picker[0]["model"], "tb-claude-m-resp[1m]");
    assert_eq!(picker[0]["label"], "m-resp（go）");
    assert_eq!(picker[1]["model"], "tb-claude-m-chat[1m]");

    // Claude Code 聚合 id：带 x-app: cli 走池 Go-1，body.model 回到池别名
    let resp = admin
        .post(url(&proxy, "/v1/messages"))
        .bearer_auth("test-key")
        .header("anthropic-version", "2023-06-01")
        .header("user-agent", "claude-cli/2.1.355 (external, sdk-cli)")
        .header("x-app", "cli")
        .json(&json!({"model": "tb-claude-m-resp[1m]", "max_tokens": 64, "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["type"], "message");
    assert_eq!(body["model"], "m-resp");
    assert_eq!(body["content"][0]["text"], "hello");

    // 子 Agent 请求（带 __SUBAGENT_MARKER__）：池请求日志 subagent=1、app=Claude Code
    let resp = admin
        .post(url(&proxy, "/v1/messages"))
        .bearer_auth("test-key")
        .header("user-agent", "claude-cli/2.1.355 (external, sdk-cli)")
        .header("x-app", "cli")
        .json(&json!({
            "model": "tb-claude-m-chat[1m]",
            "max_tokens": 64,
            "system": "You are a subagent __SUBAGENT_MARKER__",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["model"], "m-chat");

    // 不存在的聚合模型 id：400 且不新增池请求
    let db_path = proxy._tmp.path().join("test.db");
    let count_rows = |db: &std::path::Path| -> i64 {
        let conn = rusqlite::Connection::open(db).unwrap();
        conn.query_row("SELECT COUNT(*) FROM requests WHERE provider NOT IN ('codex-official','claude-official')", [], |r| r.get(0)).unwrap()
    };
    let before = count_rows(&db_path);
    let resp = admin
        .post(url(&proxy, "/v1/messages"))
        .bearer_auth("test-key")
        .header("x-app", "cli")
        .json(&json!({"model": "tb-claude-nope[1m]", "max_tokens": 64, "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["type"], "invalid_request_error");
    assert_eq!(count_rows(&db_path), before);

    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let rows: Vec<(String, i64, String)> = conn
        .prepare("SELECT app, subagent, path FROM requests ORDER BY id ASC")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].0, "Claude Code");
    assert_eq!(rows[0].1, 0);
    assert_ne!(rows[0].2, "official");
    assert_eq!(rows[1].0, "Claude Code");
    assert_eq!(rows[1].1, 1);
    assert_ne!(rows[1].2, "official");
}

#[tokio::test]
async fn multi_agent_adapters_register_providers_for_aggregate_gateway() {
    let fake = start_fake().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let localappdata = tmp.path().join("local");
    let cfg_path = tmp.path().join("config.yaml");
    let cfg_yaml = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    std::fs::write(&cfg_path, cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("missing"))
        .with_localappdata(localappdata.clone())
        .with_appdata(tmp.path().join("roaming"))
        .with_state_path(tmp.path().join("state/agents.json"));
    let proxy = spawn_proxy_with_agents(
        std::fs::read_to_string(&cfg_path).unwrap().as_str(),
        runtime,
    )
    .await;
    let admin = http();

    let listed: Value = admin
        .get(url(&proxy, "/api/agents"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids: Vec<&str> = listed["agents"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["id"].as_str())
        .collect();
    let new_agents = [
        "grokbuild", "opencode", "openclaw", "hermes", "pi", "mcode", "kimi", "dsh",
        "omp", "copilot", "workbuddy", "codebuddy", "zcode", "qoder",
    ];
    assert_eq!(ids.len(), 18, "{ids:?}");
    for id in new_agents {
        assert!(ids.contains(&id), "missing adapter {id}");
        let resp = admin
            .post(url(&proxy, &format!("/api/agents/{id}/enable")))
            .json(&json!({"confirm": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "enable {id}: {}", resp.text().await.unwrap());
    }

    let read_json = |rel: &str| -> Value {
        serde_json::from_str(&std::fs::read_to_string(home.join(rel)).unwrap()).unwrap()
    };

    // Grok Build：TOML [models] + [model.*]（Responses）
    let grok = std::fs::read_to_string(home.join(".grok/config.toml")).unwrap();
    assert!(grok.contains("default = \"m-resp\""), "{grok}");
    assert!(grok.contains("base_url = \"http://127.0.0.1:0/v1\""), "{grok}");
    assert!(grok.contains("api_backend = \"responses\""), "{grok}");
    assert!(grok.contains("[model.m-chat]"), "{grok}");

    // OpenCode：provider.tierbend OpenAI-compatible，模型表含两条路由
    let opencode = read_json(".config/opencode/opencode.json");
    assert_eq!(opencode["provider"]["tierbend"]["npm"], "@ai-sdk/openai-compatible");
    assert_eq!(opencode["provider"]["tierbend"]["options"]["baseURL"], "http://127.0.0.1:0/v1");
    assert!(opencode["provider"]["tierbend"]["models"]["m-resp"].is_object());
    assert!(opencode["provider"]["tierbend"]["models"]["m-chat"].is_object());

    // OpenClaw：models.providers.tierbend（OpenAI chat completions）
    let openclaw = read_json(".openclaw/openclaw.json");
    let oc = &openclaw["models"]["providers"]["tierbend"];
    assert_eq!(oc["api"], "openai-completions");
    assert_eq!(oc["baseUrl"], "http://127.0.0.1:0/v1");
    assert_eq!(oc["models"].as_array().unwrap().len(), 2);

    // Hermes：custom_providers 数组
    let hermes: Value = serde_yaml::from_str::<serde_json::Value>(
        &std::fs::read_to_string(home.join(".hermes/config.yaml")).unwrap(),
    )
    .unwrap();
    let hp = hermes["custom_providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "tierbend")
        .unwrap();
    assert_eq!(hp["base_url"], "http://127.0.0.1:0/v1");
    assert_eq!(hp["api_mode"], "chat_completions");
    assert!(hp["models"]["m-resp"].is_object());

    // Pi：models.json providers.tierbend
    let pi = read_json(".pi/agent/models.json");
    assert_eq!(pi["providers"]["tierbend"]["baseUrl"], "http://127.0.0.1:0/v1");
    assert_eq!(pi["providers"]["tierbend"]["api"], "openai-completions");
    assert_eq!(pi["providers"]["tierbend"]["models"].as_array().unwrap().len(), 2);

    // MiniMax Code：custom_provider.tierbend YAML
    let mcode: Value = serde_yaml::from_str::<serde_json::Value>(
        &std::fs::read_to_string(home.join(".minimax/config.yaml")).unwrap(),
    )
    .unwrap();
    let mc = &mcode["custom_provider"]["tierbend"];
    assert_eq!(mc["api"], "openai-completions");
    assert_eq!(mc["options"]["baseURL"], "http://127.0.0.1:0/v1");
    assert!(mc["models"]["m-resp"].is_object());

    // Kimi Code：config.toml [providers.tierbend] + [models.*]
    let kimi = std::fs::read_to_string(home.join(".kimi-code/config.toml")).unwrap();
    assert!(kimi.contains("[providers.tierbend]"), "{kimi}");
    assert!(kimi.contains("type = \"openai\""), "{kimi}");
    assert!(kimi.contains("provider = \"tierbend\""), "{kimi}");
    assert!(kimi.contains("m-resp"), "{kimi}");

    // DeepSeek Harness：web/desktop cordis.patch.yml 的 llm-pi-ai providers.tierbend
    for profile in ["web", "desktop"] {
        let dsh: Value = serde_yaml::from_str::<serde_json::Value>(
            &std::fs::read_to_string(
                home.join(format!(".dsh/profiles/{profile}/cordis.patch.yml")),
            )
            .unwrap(),
        )
        .unwrap();
        let entry = dsh
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == "llm-pi-ai")
            .unwrap();
        let dp = &entry["config"]["providers"]["tierbend"];
        assert_eq!(dp["api"], "openai-completions");
        assert_eq!(dp["baseURL"], "http://127.0.0.1:0/v1");
        assert_eq!(dp["models"].as_array().unwrap().len(), 2);
    }

    // Oh My Pi：models.yml providers.tierbend YAML
    let omp: Value = serde_yaml::from_str::<serde_json::Value>(
        &std::fs::read_to_string(home.join(".omp/agent/models.yml")).unwrap(),
    )
    .unwrap();
    assert_eq!(omp["providers"]["tierbend"]["api"], "openai-completions");
    assert_eq!(omp["providers"]["tierbend"]["baseUrl"], "http://127.0.0.1:0/v1");
    assert_eq!(omp["providers"]["tierbend"]["models"].as_array().unwrap().len(), 2);

    // GitHub Copilot CLI：providers.json
    let cop = read_json(".copilot/providers.json");
    let cp = cop["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "tierbend")
        .unwrap();
    assert_eq!(cp["type"], "openai");
    assert_eq!(cp["wireApi"], "completions");
    assert_eq!(cp["baseUrl"], "http://127.0.0.1:0/v1");
    assert_eq!(cop["models"].as_array().unwrap().len(), 2);

    // WorkBuddy：models.json 模型条目（两个版本路径都写）
    for rel in [".workbuddy/models.json", ".workbuddy-ai/models.json"] {
        let wb = read_json(rel);
        let arr = wb["models"].as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["url"], "http://127.0.0.1:0/v1/chat/completions");
        assert_eq!(arr[0]["ccSwitchProviderId"], "tierbend");
    }

    // CodeBuddy CLI：models.json
    let cb = read_json(".codebuddy/models.json");
    let cbm = cb["models"].as_array().unwrap();
    assert_eq!(cbm.len(), 2);
    assert_eq!(cbm[0]["url"], "http://127.0.0.1:0/v1/chat/completions");
    assert_eq!(cbm[0]["vendor"], "Tierbend");

    // ZCode：provider_config.json providerRules
    let zc = read_json(".zcode/v2/provider_config.json");
    let rules = zc["config"]["providerConfigRules"]["providerRules"]
        .as_array()
        .unwrap();
    let zr = rules
        .iter()
        .find(|r| r["providerId"] == "tierbend")
        .unwrap();
    assert_eq!(zr["config"]["api"]["type"], "openai-chat-completions");
    assert_eq!(zr["config"]["api"]["baseUrl"], "http://127.0.0.1:0/v1");
    assert_eq!(zr["config"]["modelOrder"].as_array().unwrap().len(), 2);

    // Qoder CLI：settings.json providers.tierbend（国内/国际版路径）
    for rel in [".qoder/settings.json", ".qoder-cn/settings.json"] {
        let qd = read_json(rel);
        let qp = &qd["providers"]["tierbend"];
        assert_eq!(qp["protocol"], "openai");
        assert_eq!(qp["baseUrl"], "http://127.0.0.1:0/v1");
        assert_eq!(qp["models"].as_array().unwrap().len(), 2);
    }

    // 停用新增 Agent 恢复/清理快照
    let resp = admin
        .post(url(&proxy, "/api/agents/grokbuild/disable"))
        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert!(!home.join(".grok/config.toml").exists());
    let resp = admin
        .post(url(&proxy, "/api/agents/opencode/disable"))
        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert!(!home.join(".config/opencode/opencode.json").exists());
}

#[tokio::test]
async fn agent_reasoning_levels_injected_per_client_format() {
    let fake = start_fake().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let cfg_path = tmp.path().join("config.yaml");
    let providers = format!(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:{fake}/go/v1
    auth: bearer
    supports_reasoning_effort: true
    reasoning_effort_levels: [low, high, max]
    default_reasoning_effort: max
    accounts:
      - name: Go-1
        api_key: good-key-1
        max_concurrency: 2
  - name: ds
    wire: chat
    base_url: http://127.0.0.1:{fake}/ds/v1
    auth: bearer
    accounts:
      - name: DS-1
        api_key: good-key-2
        max_concurrency: 2
"#
    );
    let routes = r#"  m-resp:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
  m-chat:
    - {provider: ds, upstream_model: upstream-chat, priority: 1}
"#;
    let cfg_yaml = base_cfg(&providers, routes, "", "m-resp");
    std::fs::write(&cfg_path, cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("missing"))
        .with_state_path(tmp.path().join("state/agents.json"));
    let proxy = spawn_proxy_with_agents(
        std::fs::read_to_string(&cfg_path).unwrap().as_str(),
        runtime,
    )
    .await;
    let admin = http();
    for id in ["zcode", "dsh", "kimi"] {
        let resp = admin
            .post(url(&proxy, &format!("/api/agents/{id}/enable")))
            .json(&json!({"confirm": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "enable {id}: {}", resp.text().await.unwrap());
    }
    let read_json = |rel: &str| -> Value {
        serde_json::from_str(&std::fs::read_to_string(home.join(rel)).unwrap()).unwrap()
    };

    // ZCode：providerModelRules 写入 reasoningLevel.values 与 Chat 映射，仅对有原生档位的模型
    let zc = read_json(".zcode/v2/provider_config.json");
    let rules = zc["config"]["modelConfigRules"]["providerModelRules"]
        .as_array()
        .unwrap();
    let tier_rules: Vec<&Value> = rules
        .iter()
        .filter(|r| r["providerId"] == "tierbend")
        .collect();
    assert_eq!(tier_rules.len(), 1, "{zc}");
    assert_eq!(tier_rules[0]["modelId"], "m-resp");
    assert_eq!(
        tier_rules[0]["config"]["optionSpecs"]["reasoningLevel"]["values"],
        json!(["low", "high", "max"]),
        "{zc}"
    );
    let map = tier_rules[0]["config"]["optionSpecs"]["reasoningLevel"]["map"]
        .as_str()
        .unwrap();
    assert!(map.contains("reasoning_effort"), "{map}");
    assert!(
        zc["config"]["modelConfigRules"]["manualProviderModelRules"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["providerId"] != "tierbend"),
        "{zc}"
    );
    // 重复写入保持幂等，不产生重复规则
    let resp = admin
        .post(url(&proxy, "/api/agents/zcode/enable"))
        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let zc2 = read_json(".zcode/v2/provider_config.json");
    assert_eq!(
        zc2["config"]["modelConfigRules"]["providerModelRules"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["providerId"] == "tierbend")
            .count(),
        1,
        "{zc2}"
    );

    // DeepSeek Harness：llm-pi-ai 模型 reasoningEfforts（off 对应 none）
    let dsh: Value = serde_yaml::from_str::<serde_json::Value>(
        &std::fs::read_to_string(home.join(".dsh/profiles/web/cordis.patch.yml")).unwrap(),
    )
    .unwrap();
    let entry = dsh
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == "llm-pi-ai")
        .unwrap();
    let dsh_models = entry["config"]["providers"]["tierbend"]["models"]
        .as_array()
        .unwrap();
    let dsh_resp = dsh_models.iter().find(|m| m["id"] == "m-resp").unwrap();
    assert_eq!(
        dsh_resp["reasoningEfforts"],
        json!({"low": "low", "high": "high", "max": "max"}),
        "{dsh}"
    );
    let dsh_chat = dsh_models.iter().find(|m| m["id"] == "m-chat").unwrap();
    assert!(dsh_chat.get("reasoningEfforts").is_none(), "{dsh}");

    // Kimi Code：support_efforts + default_effort
    let kimi = std::fs::read_to_string(home.join(".kimi-code/config.toml")).unwrap();
    let resp_block = kimi
        .split("[models.m-resp]")
        .nth(1)
        .unwrap()
        .split("
[")
        .next()
        .unwrap();
    assert!(resp_block.contains("support_efforts = ["), "{kimi}");
    assert!(
        resp_block.contains("\"low\"") && resp_block.contains("\"high\"") && resp_block.contains("\"max\""),
        "{kimi}"
    );
    assert!(resp_block.contains("default_effort = \"max\""), "{kimi}");
    let chat_block = kimi
        .split("[models.m-chat]")
        .nth(1)
        .unwrap()
        .split("
[")
        .next()
        .unwrap();
    assert!(!chat_block.contains("support_efforts"), "{kimi}");
}

#[tokio::test]
async fn agent_config_path_override_writes_custom_file_and_restores() {
    let fake = start_fake().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let localappdata = tmp.path().join("local");
    let cfg_path = tmp.path().join("config.yaml");
    let cfg_yaml = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    std::fs::write(&cfg_path, cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("missing"))
        .with_localappdata(localappdata.clone())
        .with_appdata(tmp.path().join("roaming"))
        .with_state_path(tmp.path().join("state/agents.json"));
    let proxy = spawn_proxy_with_agents(
        std::fs::read_to_string(&cfg_path).unwrap().as_str(),
        runtime,
    )
    .await;
    let admin = http();
    let default_path = home.join(".copilot").join("providers.json");
    let default_str = default_path.to_string_lossy().to_string();
    let custom_path = home.join("custom").join("copilot-providers.json");
    let custom_str = custom_path.to_string_lossy().to_string();

    let listed: Value = admin
        .get(url(&proxy, "/api/agents"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let copilot = listed["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "copilot")
        .unwrap();
    assert_eq!(copilot["default_config_path"], default_str.as_str(), "{copilot}");
    assert!(copilot["config_path"].is_null(), "{copilot}");
    assert_eq!(copilot["files"][0], default_str.as_str(), "{copilot}");

    // 模板路径：{home} 按运行时 home 展开后写入
    let resp = admin
        .put(url(&proxy, "/api/agents/copilot/config"))
        .json(&json!({"aggregation": "all", "config_path": "{home}/custom/copilot-providers.json"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let listed: Value = admin
        .get(url(&proxy, "/api/agents"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let copilot = listed["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "copilot")
        .unwrap();
    assert_eq!(copilot["config_path"], "{home}/custom/copilot-providers.json");
    assert_eq!(copilot["files"][0], custom_str.as_str(), "{copilot}");

    let resp = admin
        .post(url(&proxy, "/api/agents/copilot/enable"))
        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    assert!(custom_path.is_file(), "custom config should be created");
    assert!(!default_path.exists(), "default config should stay untouched");
    let body = std::fs::read_to_string(&custom_path).unwrap();
    assert!(body.contains("tierbend"), "{body}");

    let resp = admin
        .post(url(&proxy, "/api/agents/copilot/disable"))
        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    assert!(!custom_path.exists(), "custom config should be removed on disable");

    // 传空字符串清空覆盖，回到默认路径
    let resp = admin
        .put(url(&proxy, "/api/agents/copilot/config"))
        .json(&json!({"aggregation": "all", "config_path": ""}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let listed: Value = admin
        .get(url(&proxy, "/api/agents"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let copilot = listed["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "copilot")
        .unwrap();
    assert!(copilot["config_path"].is_null(), "{copilot}");
    assert_eq!(copilot["files"][0], default_str.as_str(), "{copilot}");

    // 指向目录应拒绝
    let dir = home.join("some-dir");
    std::fs::create_dir_all(&dir).unwrap();
    let resp = admin
        .put(url(&proxy, "/api/agents/copilot/config"))
        .json(&json!({"aggregation": "all", "config_path": dir.to_string_lossy()}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400, "{}", resp.text().await.unwrap());
}
