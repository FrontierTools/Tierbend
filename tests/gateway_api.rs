mod common;
use common::*;

#[tokio::test]
async fn usage_api_buckets_and_monthly_progress() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: quota
    wire: responses
    base_url: http://127.0.0.1:{fake}/quota/v1
    auth: bearer
    accounts:
      - name: U-1
        api_key: good-key-1
        max_concurrency: 2
        quota:
          limit: 10000
          period_seconds: 2592000
      - name: U-2
        api_key: good-key-2
        max_concurrency: 2
"#
    );
    let pricing = r#"
pricing:
  unit: 额度点
  default:
    input_per_million: 1000000
    output_per_million: 0
    cache_read_per_million: 0
    cache_create_per_million: 0
"#;
    let routes = r#"  m-quota:
    - {provider: quota, upstream_model: quota-ok, priority: 1}
"#;
    let cfg = base_cfg(&providers, routes, pricing, "m-quota");
    let proxy = spawn_proxy(&cfg).await;
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-quota","input":"hi"})).await;
    assert_eq!(resp.status(), 200);

    let today: Value = http()
        .get(url(&proxy, "/api/usage?range=today"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(today["buckets"].as_array().unwrap().len(), 24);
    let bucket_requests: i64 = today["buckets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["total"]["requests"].as_i64().unwrap_or(0))
        .sum();
    assert_eq!(bucket_requests, 1);
    assert_eq!(today["summary"]["requests"], 1);
    assert_eq!(today["summary"]["tokens"], 1000);
    let monthly = &today["monthly"];
    assert!(monthly["capacity_units"].as_f64().unwrap() > 0.0);
    let acc = monthly["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "U-1")
        .unwrap();
    assert_eq!(acc["metered"], true);
    assert!(acc["progress"].as_f64().unwrap() > 0.0);
    assert_eq!(monthly["trend"].as_array().unwrap().len(), 6);

    let week: Value = http()
        .get(url(&proxy, "/api/usage?range=7d"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(week["buckets"].as_array().unwrap().len(), 7);
    let all: Value = http()
        .get(url(&proxy, "/api/usage?range=all"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!all["buckets"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn provider_edit_persists_and_hot_reloads() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    let client = http();

    // 修改 go 供应商：新增 Go-2 账号并新增一条路由 m-added
    let edit = json!({
        "wire": "responses",
        "base_url": format!("http://127.0.0.1:{fake}/go/v1"),
        "auth": "bearer",
        "proxy": "direct",
        "accounts": [
            {"name": "Go-1", "max_concurrency": 3, "quota_limit": 5000, "quota_period_seconds": 604800},
            {"name": "Go-2", "api_key": "good-key-2", "max_concurrency": 1, "quota_limit": 0}
        ],
        "routes": [{"alias": "m-added", "upstream_model": "upstream-ok"}]
    });
    let resp = client
        .put(url(&proxy, "/api/providers/go"))
        .json(&edit)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());

    // 思考强度档位可保存、热重载并从 /api/config 返回；未知档位被拒绝
    let levels_edit = json!({
        "wire": "responses",
        "base_url": format!("http://127.0.0.1:{fake}/go/v1"),
        "auth": "bearer",
        "reasoning_effort_levels": ["max", "low", "high"],
        "default_reasoning_effort": "low",
        "accounts": [{"name": "Go-1", "max_concurrency": 3}, {"name": "Go-2", "max_concurrency": 1}],
        "routes": []
    });
    let resp = client
        .put(url(&proxy, "/api/providers/go"))
        .json(&levels_edit)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let cfg_now: Value = client.get(url(&proxy, "/api/config")).send().await.unwrap().json().await.unwrap();
    let go = cfg_now["providers"].as_array().unwrap().iter().find(|p| p["name"] == "go").unwrap();
    assert_eq!(go["reasoning_effort_levels"], json!(["low", "high", "max"]), "{go}");
    assert_eq!(go["effective_reasoning_effort_levels"], json!(["low", "high", "max"]), "{go}");
    assert_eq!(go["default_reasoning_effort"], "low", "{go}");
    let saved = std::fs::read_to_string(&proxy.cfg_path).unwrap();
    assert!(saved.contains("reasoning_effort_levels"), "{saved}");
    assert!(saved.contains("default_reasoning_effort"), "{saved}");
    let bad = json!({
        "wire": "responses",
        "base_url": format!("http://127.0.0.1:{fake}/go/v1"),
        "auth": "bearer",
        "reasoning_effort_levels": ["turbo"],
        "accounts": [{"name": "Go-1", "max_concurrency": 3}, {"name": "Go-2", "max_concurrency": 1}],
        "routes": []
    });
    let resp = client
        .put(url(&proxy, "/api/providers/go"))
        .json(&bad)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400, "{}", resp.text().await.unwrap());

    // 热重载后模型清单包含新路由
    let models: Value = client
        .get(url(&proxy, "/v1/models"))
        .bearer_auth("test-key")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids: Vec<&str> = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert!(ids.contains(&"m-added"), "{ids:?}");

    // 新账号可被调度
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-added","input":"hi"})).await;
    assert_eq!(resp.status(), 200);
    let acc = resp.headers()["x-tierbend-account"].to_str().unwrap().to_string();
    assert!(acc == "Go-1" || acc == "Go-2", "acc={acc}");

    // 配置已落盘且密钥保留在 account 配置里（不在响应里回显）
    let saved = std::fs::read_to_string(&proxy.cfg_path).unwrap();
    assert!(saved.contains("Go-2"), "{saved}");
    assert!(saved.contains("m-added"), "{saved}");
    assert!(saved.contains("quota"), "{saved}");

    // 不存在的供应商 -> 400/404 类错误（由配置校验返回 400）
    let resp = client
        .put(url(&proxy, "/api/providers/nope"))
        .json(&json!({"base_url":"http://x", "accounts":[{"name":"a"}]}))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_client_error());

    // 网络代理设置可编辑并热重载
    let resp = client
        .put(url(&proxy, "/api/network"))
        .json(&json!({
            "mode": "manual",
            "url": "http://127.0.0.1:7890",
            "candidates": ["http://127.0.0.1:7890"],
            "ports": [7890, 7897],
            "probe_url": "https://example.com/health",
            "failure_probe_debounce_seconds": 7,
            "probe_timeout_seconds": 0.8
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let cfg_resp: Value = client
        .get(url(&proxy, "/api/network"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg_resp["settings"]["mode"], "manual");
    assert_eq!(cfg_resp["settings"]["url"], "http://127.0.0.1:7890");
    assert_eq!(cfg_resp["settings"]["probe_url"], "https://example.com/health");
    assert_eq!(cfg_resp["settings"]["failure_probe_debounce_seconds"], 7);
    assert!(cfg_resp["proxy"]["state"].is_string(), "{cfg_resp}");
    assert!(cfg_resp["providers"].is_array(), "{cfg_resp}");

    // 手动检测端点：立即探测并返回全局状态（此处代理未监听 -> down）
    let probe_resp: Value = client
        .post(url(&proxy, "/api/network/probe"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(probe_resp["ok"], true, "{probe_resp}");
    assert!(probe_resp["proxy"]["state"].is_string(), "{probe_resp}");
}

#[tokio::test]
async fn provider_create_appends_accounts_and_resolves_duplicate_names() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    let client = http();
    let base_url = format!("http://127.0.0.1:{fake}/go/v1");

    // 第一次添加：记录 billing_mode/preset 并创建 supplier 账号
    let first = json!({
        "name": "goish",
        "wire": "responses",
        "base_url": base_url,
        "auth": "bearer",
        "billing_mode": "plan",
        "preset": "opencode-go",
        "accounts": [{"name": "Goish-1", "api_key": "goish-key-1", "max_concurrency": 2}],
        "routes": [{"alias": "m-goish", "upstream_model": "upstream-ok"}]
    });
    let resp = client
        .post(url(&proxy, "/api/providers"))
        .json(&first)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let created: Value = resp.json().await.unwrap();
    assert_eq!(created["appended"], false, "{created}");
    assert_eq!(created["added_accounts"], json!(["Goish-1"]), "{created}");

    // 第二次添加同名供应商（不同键）：追加账号而不是覆盖；重名按顺序递增 Goish-1 -> Goish-2
    let second = json!({
        "name": "goish",
        "wire": "responses",
        "base_url": base_url,
        "auth": "bearer",
        "accounts": [{"name": "Goish-1", "api_key": "goish-key-2", "max_concurrency": 3}],
        "routes": [{"alias": "m-goish", "upstream_model": "upstream-other"}]
    });
    let resp = client
        .post(url(&proxy, "/api/providers"))
        .json(&second)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let appended: Value = resp.json().await.unwrap();
    assert_eq!(appended["appended"], true, "{appended}");
    assert_eq!(appended["added_accounts"], json!(["Goish-2"]), "{appended}");

    let cfg_now: Value = client
        .get(url(&proxy, "/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let p = cfg_now["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "goish")
        .unwrap();
    assert_eq!(p["billing_mode"], "plan", "{p}");
    assert_eq!(p["preset"], "opencode-go", "{p}");
    assert_eq!(p["base_url"], base_url, "{p}");
    let names: Vec<&str> = p["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["name"].as_str())
        .collect();
    assert_eq!(names, vec!["Goish-1", "Goish-2"], "{p}");
    let route = cfg_now["routes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["alias"] == "m-goish")
        .unwrap();
    assert_eq!(route["targets"][0]["upstream_model"], "upstream-ok", "{route}");
    assert!(
        route["targets"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["upstream_model"] != "upstream-other"),
        "追加账号不应改写已有路由：{route}"
    );

}

#[tokio::test]
async fn opencode_billing_modes_and_preset_options() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    let client = http();

    // 预设列表：OpenCode 同时提供 套餐 / 余额 两种计费选项
    let presets: Value = client
        .get(url(&proxy, "/api/presets"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let opencode = presets["presets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "opencode-go")
        .unwrap();
    let options = opencode["billing_options"].as_array().unwrap();
    assert_eq!(options.len(), 2, "{opencode}");
    assert_eq!(options[0]["id"], "plan", "{opencode}");
    assert_eq!(options[1]["id"], "balance", "{opencode}");
    assert_eq!(
        options[0]["base_url"], "https://opencode.ai/zen/go/v1",
        "{opencode}"
    );
    assert_eq!(
        options[1]["base_url"],
        "https://opencode.ai/inference/openai/v1",
        "{opencode}"
    );
    assert_eq!(opencode["name"], "OpenCode", "{opencode}");

    // 余额模式：即使 base_url 指向 /zen/go，显式 billing_mode=balance 也覆盖自动推断
    let edit = json!({
        "wire": "responses",
        "base_url": "https://opencode.ai/zen/go/v1",
        "usage_url": "",
        "auth": "bearer",
        "billing_mode": "balance",
        "accounts": [{"name": "Go-1", "max_concurrency": 2}],
        "routes": []
    });
    let resp = client
        .put(url(&proxy, "/api/providers/go"))
        .json(&edit)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let cfg_now: Value = client
        .get(url(&proxy, "/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let go = cfg_now["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "go")
        .unwrap();
    assert_eq!(go["billing_mode"], "balance", "{go}");

    // 无效计费方式被拒绝
    let bad = json!({
        "wire": "responses",
        "base_url": "https://opencode.ai/zen/go/v1",
        "auth": "bearer",
        "billing_mode": "credits",
        "accounts": [{"name": "Go-1", "max_concurrency": 2}],
        "routes": []
    });
    let resp = client
        .put(url(&proxy, "/api/providers/go"))
        .json(&bad)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);

    // 清空 billing_mode 后回到按地址推断（/zen/go -> plan）
    let clear = json!({
        "wire": "responses",
        "base_url": "https://opencode.ai/zen/go/v1",
        "auth": "bearer",
        "billing_mode": "",
        "accounts": [{"name": "Go-1", "max_concurrency": 2}],
        "routes": []
    });
    let resp = client
        .put(url(&proxy, "/api/providers/go"))
        .json(&clear)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let cfg_now: Value = client
        .get(url(&proxy, "/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let go = cfg_now["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "go")
        .unwrap();
    assert_eq!(go["billing_mode"], "plan", "{go}");
}

#[tokio::test]
async fn duplicate_keys_warning_and_monthly_capacity_dedupe() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:{fake}/go/v1
    auth: bearer
    accounts:
      - name: Go-1
        api_key: shared-key
        max_concurrency: 1
        quota:
          limit: 1000
          period_seconds: 2592000
      - name: Go-2
        api_key: shared-key
        max_concurrency: 1
        quota:
          limit: 1000
          period_seconds: 2592000
      - name: Go-3
        api_key: good-key-3
        max_concurrency: 1
        quota:
          limit: 1000
          period_seconds: 2592000
"#
    );
    let routes = r#"  m-ok:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
"#;
    let cfg = base_cfg(&providers, routes, "", "m-ok");
    let proxy = spawn_proxy(&cfg).await;
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-ok","input":"hi"})).await;
    assert_eq!(resp.status(), 200);

    let overview: Value = http()
        .get(url(&proxy, "/api/overview"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let dups = overview["warnings"]["duplicate_keys"].as_array().unwrap();
    assert_eq!(dups.len(), 1, "{overview}");
    let names: Vec<&str> = dups[0]["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["name"].as_str())
        .collect();
    assert!(names.contains(&"Go-1") && names.contains(&"Go-2"));
    assert!(!names.contains(&"Go-3"));

    let usage: Value = http()
        .get(url(&proxy, "/api/usage?range=today"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let monthly = &usage["monthly"];
    // 三个账号都配了 1000 月额度：共享密钥的 Go-2 只复用 Go-1 的容量，总容量按 2 份额度计。
    let cap = monthly["capacity_units"].as_f64().unwrap();
    assert!((cap - 2000.0).abs() < 1e-6, "capacity={cap}");
    let go2 = monthly["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "Go-2")
        .unwrap();
    assert_eq!(go2["shared_quota_with"], "Go-1");
}

#[tokio::test]
async fn proxy_auto_falls_back_to_local_proxy() {
    let proxy_port = start_http_proxy_stub().await;
    let yaml = format!(
        r#"
server:
  host: 127.0.0.1
  port: 0
  client_keys: [test-key]
  db_path: test.db
  max_inflight: 64
pool:
  strategy: progress
  max_attempts: 1
  queue_timeout_seconds: 2
network:
  proxy:
    mode: manual
    candidates: ["http://127.0.0.1:{proxy_port}"]
    probe_url: "http://192.0.2.1:9/v1"
    failure_probe_debounce_seconds: 0
    probe_timeout_seconds: 0.3
providers:
  - name: remote
    wire: responses
    base_url: http://192.0.2.1:9/v1
    auth: bearer
    accounts:
      - name: R-1
        api_key: good-key-1
        max_concurrency: 1
routes:
  m-remote:
    - {{provider: remote, upstream_model: upstream-ok, priority: 1}}
"#
    );
    let proxy = spawn_proxy(&yaml).await;
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-remote","input":"hi"})).await;
    assert_eq!(resp.status(), 200, "直连不可用时应自动走本地代理");
    let path = resp.headers()["x-tierbend-path"].to_str().unwrap().to_string();
    assert!(path.starts_with("proxy:"), "path={path}");
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["output"][0]["content"][0]["text"], "hello");
}

#[tokio::test]
async fn proxy_auto_prefers_direct_when_both_work() {
    let Some(ip) = local_non_loopback_ip() else {
        return;
    };
    let target_app = Router::new()
        .route("/v1", get(|| async { "ok" }))
        .route("/v1/responses", post(fake_responses))
        .route("/v1/chat/completions", post(fake_chat));
    let target_listener = match tokio::net::TcpListener::bind((ip, 0)).await {
        Ok(l) => l,
        Err(_) => return,
    };
    let target_port = target_listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(target_listener, target_app).await;
    });
    let proxy_port = start_http_proxy_stub().await;
    let base = format!("http://{ip}:{target_port}/v1");
    let yaml = format!(
        r#"
server:
  host: 127.0.0.1
  port: 0
  client_keys: [test-key]
  db_path: test.db
  max_inflight: 64
pool:
  strategy: progress
  max_attempts: 1
  queue_timeout_seconds: 2
network:
  proxy:
    mode: manual
    candidates: ["http://127.0.0.1:{proxy_port}"]
    probe_url: "http://192.0.2.1:9/v1"
    failure_probe_debounce_seconds: 0
    probe_timeout_seconds: 1.0
providers:
  - name: remote
    wire: responses
    base_url: {base}
    auth: bearer
    accounts:
      - name: R-1
        api_key: good-key-1
        max_concurrency: 1
routes:
  m-remote:
    - {{provider: remote, upstream_model: upstream-ok, priority: 1}}
"#
    );
    let proxy = spawn_proxy(&yaml).await;
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-remote","input":"hi"})).await;
    assert_eq!(resp.status(), 200, "直连可用时应直连成功");
    let path = resp.headers()["x-tierbend-path"].to_str().unwrap().to_string();
    assert_eq!(path, "direct", "直连与代理都通时应默认直连，而不是走代理");
}

#[test]
fn config_pool_rejects_official_login_and_disables_keyless_accounts() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.yaml");
    let base = r#"
server:
  db_path: test.db
providers:
  - name: p
    wire: responses
    base_url: http://127.0.0.1:1/v1
    auth: bearer
    accounts:
      - name: official
        max_concurrency: 1
routes:
  m:
    - {provider: p, upstream_model: upstream}
"#;
    // 官方账号登录字段不在 schema 中，直接拒绝
    let with_oauth = base.replace(
        "      - name: official\n        max_concurrency: 1",
        "      - name: official\n        oauth:\n          access_token: tok\n        max_concurrency: 1",
    );
    let err = config::load_with_text(&cfg_path, &with_oauth)
        .expect_err("official login field must be rejected")
        .to_string();
    assert!(err.to_lowercase().contains("oauth"), "{err}");

    // 无 API Key 的占位账号可加载但保持停用，不会进入调度池
    std::fs::write(&cfg_path, base).unwrap();
    let cfg = config::load_with_text(&cfg_path, base).unwrap();
    let state = server::AppState::new(Arc::new(cfg.clone())).unwrap();
    let snaps = state.pool.snapshot();
    let acc = snaps.iter().find(|a| a["name"] == "official").unwrap();
    assert_eq!(acc["state"], "disabled");

    // 面板保存时新增账号必须提供 API Key 或 key 环境变量
    let edit = tierbend::config_edit::ProviderEdit {
        name: "p".into(),
        accounts: Some(vec![tierbend::config_edit::AccountEdit {
            name: "new-acc".into(),
            ..Default::default()
        }]),
        ..Default::default()
    };
    let err = tierbend::config_edit::save_provider(&state.cfg, &edit)
        .expect_err("keyless account must be rejected on save")
        .to_string();
    assert!(err.contains("API Key"), "{err}");
}

#[test]
fn security_defaults_generate_secrets_and_validate_usage_url() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.yaml");
    let yaml = r#"
server:
  client_keys: [sk-local-pool-please-change]
  dashboard_token: ""
providers:
  - name: p
    wire: responses
    base_url: https://api.example.com/v1
    usage_url: https://api.example.com/v1/usage
    auth: bearer
    accounts:
      - name: a
        api_key: good-key
routes:
  m:
    - {provider: p, upstream_model: upstream}
"#;
    std::fs::write(&cfg_path, yaml).unwrap();
    let cfg = config::load_with_text(&cfg_path, yaml).unwrap();
    let key = &cfg.server.client_keys[0];
    assert!(key.starts_with("sk-tb-"), "{key}");
    assert!(!key.contains("please-change"));
    assert!(key.len() >= 20);
    assert!(cfg.server.client_key_auto);
    assert!(cfg.server.dashboard_token_auto);
    assert!(cfg.server.dashboard_token.len() >= 16);

    // 持久化到 .tierbend/secrets.json，重启复用同一随机值
    let sidecar = cfg_path.parent().unwrap().join(".tierbend").join("secrets.json");
    assert!(sidecar.is_file());
    let again = config::load(&cfg_path).unwrap();
    assert_eq!(again.server.client_keys, cfg.server.client_keys);
    assert_eq!(again.server.dashboard_token, cfg.server.dashboard_token);

    // usage_url：https 与回环 http 允许；远端明文 http 拒绝
    assert!(config::validate_usage_url("https://api.example.com/usage").is_ok());
    assert!(config::validate_usage_url("http://127.0.0.1:8080/usage").is_ok());
    assert!(config::validate_usage_url("http://api.example.com/usage").is_err());
    let bad = yaml.replace(
        "usage_url: https://api.example.com/v1/usage",
        "usage_url: http://api.example.com/v1/usage",
    );
    let err = config::load_with_text(&cfg_path, &bad)
        .expect_err("non-loopback http usage_url must be rejected")
        .to_string();
    assert!(err.contains("usage_url"), "{err}");
}

#[tokio::test]
async fn admin_guard_requires_token_and_same_origin() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    let client = http_no_admin();
    let base = format!("http://{}", proxy.addr);

    // 无口令 / 错口令 401
    let resp = client.get(url(&proxy, "/api/overview")).send().await.unwrap();
    assert_eq!(resp.status(), 401);
    let resp = client
        .get(url(&proxy, "/api/overview"))
        .header("x-pool-token", "wrong")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);

    // 正确口令 + 跨源 Origin → 403
    let resp = client
        .get(url(&proxy, "/api/overview"))
        .header("x-pool-token", "test-admin")
        .header("origin", "http://evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
    let resp = client
        .get(url(&proxy, "/api/overview"))
        .header("x-pool-token", "test-admin")
        .header("sec-fetch-site", "cross-site")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);

    // 正确口令 + 同源 Origin → 200
    let resp = client
        .get(url(&proxy, "/api/overview"))
        .header("x-pool-token", "test-admin")
        .header("origin", base.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    // 显式非法 Host（DNS rebinding）→ 403
    let resp = client
        .get(url(&proxy, "/api/overview"))
        .header("x-pool-token", "test-admin")
        .header("host", "evil.example:80")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
}

#[tokio::test]
async fn provider_routes_replace_delete_backup_and_validation() {
    let fake = start_fake().await;
    let routes = r#"  m-shared:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
    - {provider: ds, upstream_model: upstream-chat, priority: 2}
  m-ds:
    - {provider: ds, upstream_model: upstream-chat, priority: 1}
"#;
    let cfg = base_cfg(&providers_go_ds(fake), routes, "", "m-shared");
    let proxy = spawn_proxy(&cfg).await;
    let client = http();

    // replace_routes=true 且 routes 为空：移除 go 在所有路由中的目标；m-shared 保留 ds，m-ds 保留
    let edit = json!({
        "accounts": [{"name": "Go-1", "max_concurrency": 2}],
        "routes": [],
        "replace_routes": true
    });
    let resp = client.put(url(&proxy, "/api/providers/go")).json(&edit).send().await.unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let cfg_now: Value = client.get(url(&proxy, "/api/config")).send().await.unwrap().json().await.unwrap();
    let names: Vec<&str> = cfg_now["routes"].as_array().unwrap().iter().map(|r| r["alias"].as_str().unwrap()).collect();
    assert!(!names.contains(&"m-shared") || cfg_now["routes"].as_array().unwrap().iter().any(|r| r["alias"] == "m-shared" && r["targets"].as_array().unwrap().iter().all(|t| t["provider"] == "ds")));
    assert!(cfg_now["routes"].as_array().unwrap().iter().all(|r| r["targets"].as_array().unwrap().iter().all(|t| t["provider"] != "go")));

    // 原子写入的备份文件存在且新文件顶部带改写说明
    let backup = proxy.cfg_path.with_file_name("config.yaml.bak");
    assert!(backup.is_file(), "backup should exist");
    let saved = std::fs::read_to_string(&proxy.cfg_path).unwrap();
    assert!(saved.contains("Tierbend 面板保存改写"), "{saved}");

    // 重新添加路由（带 priority）
    let edit = json!({
        "accounts": [{"name": "Go-1", "max_concurrency": 2}],
        "routes": [{"alias": "m-new", "upstream_model": "upstream-ok", "priority": 3}],
        "replace_routes": true
    });
    let resp = client.put(url(&proxy, "/api/providers/go")).json(&edit).send().await.unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let cfg_now: Value = client.get(url(&proxy, "/api/config")).send().await.unwrap().json().await.unwrap();
    let new_route = cfg_now["routes"].as_array().unwrap().iter().find(|r| r["alias"] == "m-new").unwrap();
    assert_eq!(new_route["targets"][0]["provider"], "go");
    assert_eq!(new_route["targets"][0]["priority"], 3);

    // 非法路由行必须报错而不是静默丢弃
    let bad = json!({
        "accounts": [{"name": "Go-1", "max_concurrency": 2}],
        "routes": [{"alias": "", "upstream_model": "x"}],
        "replace_routes": true
    });
    let resp = client.put(url(&proxy, "/api/providers/go")).json(&bad).send().await.unwrap();
    assert_eq!(resp.status(), 400);
    let cfg_still: Value = client.get(url(&proxy, "/api/config")).send().await.unwrap().json().await.unwrap();
    assert!(cfg_still["routes"].as_array().unwrap().iter().any(|r| r["alias"] == "m-new"));

    // 删除仍被路由引用的供应商：自动清理路由引用后成功
    let resp = client.delete(url(&proxy, "/api/providers/go")).send().await.unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let cfg_after: Value = client.get(url(&proxy, "/api/config")).send().await.unwrap().json().await.unwrap();
    assert!(cfg_after["providers"].as_array().unwrap().iter().all(|p| p["name"] != "go"));
    assert!(cfg_after["routes"].as_array().unwrap().iter().all(|r| r["alias"] != "m-new"));

    // 删除承载全部路由的最后一个供应商 → 拒绝
    let resp = client.delete(url(&proxy, "/api/providers/ds")).send().await.unwrap();
    assert_eq!(resp.status(), 400);
}

#[tokio::test]
async fn codex_official_proxy_failure_then_open_proxy_retry_and_probe_cache() {
    let _env_lock = official_base_test_lock().lock().await;
    // 预留一个本地代理端口，但先不启动代理（模拟「没开代理」）
    let reserved = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_port = reserved.local_addr().unwrap().port();
    drop(reserved);

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    std::fs::write(
        home.join(".codex/auth.json"),
        r#"{"auth_mode":"chatgpt","tokens":{"access_token":"official-access-token","account_id":"acct-123","refresh_token":"r"}}"#,
    )
    .unwrap();
    let cfg_yaml = format!(
        r#"
server:
  host: 127.0.0.1
  port: 0
  client_keys: [test-key]
  dashboard_token: test-admin
  db_path: test.db
  default_model: m-pool
network:
  proxy:
    mode: manual
    url: "http://127.0.0.1:{proxy_port}"
    candidates: []
    ports: []
    probe_url: "http://192.0.2.1:9/probe"
    failure_probe_debounce_seconds: 0
    probe_timeout_seconds: 0.2
pool:
  strategy: progress
  max_attempts: 1
providers:
  - name: go
    wire: responses
    base_url: http://127.0.0.1:9/go/v1
    auth: bearer
    accounts:
      - name: Go-1
        api_key: good-key-1
        max_concurrency: 1
routes:
  m-pool:
    - {{provider: go, upstream_model: upstream-ok, priority: 1}}
"#
    );
    let path = tmp.path().join("cfg.yaml");
    std::fs::write(&path, &cfg_yaml).unwrap();
    let cfg = config::load(&path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("agents-missing"))
        .with_state_path(tmp.path().join("state/agents.json"));
    let proxy = spawn_proxy_with_agents(&cfg_yaml, runtime).await;
    // 用本机非回环 IP 的未监听端口模拟“直连不可达”（连接立即被拒绝，测试不需要等超时）。
    let Some(ip) = local_non_loopback_ip() else {
        return;
    };
    let reserved_direct = tokio::net::TcpListener::bind((ip, 0)).await.unwrap();
    let direct_port = reserved_direct.local_addr().unwrap().port();
    drop(reserved_direct);
    let _env = OfficialBaseEnvGuard::set(&format!("http://{ip}:{direct_port}"));
    let client = http_no_admin();

    // 代理未开 + 直连不可达：第一次请求失败（502），但已经清掉失败缓存
    let resp = client
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("official-access-token")
        .json(&json!({"model": "gpt-6.3-astra", "input": "main"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 502, "{}", resp.text().await.unwrap());

    // 启动一个极简 HTTP 代理：GET 探测返回 200，POST /responses 直接返回官方 JSON，
    // GET /models 返回模型列表；probe_count 只统计非 /models 的 GET 探测。
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", proxy_port))
        .await
        .unwrap();
    let probe_count = Arc::new(AtomicUsize::new(0));
    let probe_count_task = Arc::clone(&probe_count);
    let proxy_task = tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                break;
            };
            let probe_count = Arc::clone(&probe_count_task);
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = [0u8; 8192];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]);
                let first = head.lines().next().unwrap_or("").to_string();
                let (status, body) = if first.starts_with("POST ") {
                    (
                        "200 OK",
                        r#"{"id":"resp_ok","object":"response","status":"completed","model":"gpt-6.3-astra","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"official-ok"}]}],"usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}}"#.to_string(),
                    )
                } else if first.contains("/models") {
                    (
                        "200 OK",
                        r#"{"models":[{"slug":"gpt-6.3-astra","display_name":"GPT-6.3-Astra"}]}"#.to_string(),
                    )
                } else {
                    probe_count.fetch_add(1, Ordering::SeqCst);
                    ("200 OK", "ok".to_string())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            });
        }
    });

    // 打开代理后再次请求：立即重新探测并走代理成功
    let resp = client
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("official-access-token")
        .json(&json!({"model": "gpt-6.3-astra", "input": "main"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["status"], "completed", "{body}");
    assert_eq!(probe_count.load(Ordering::SeqCst), 1);

    // 缓存期内重复请求与 /models 复用同一代理路径，不再重复探测
    for _ in 0..2 {
        let resp = client
            .post(url(&proxy, "/v1/responses"))
            .bearer_auth("official-access-token")
            .json(&json!({"model": "gpt-6.3-astra", "input": "again"}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    }
    let resp = client
        .get(url(&proxy, "/v1/models"))
        .bearer_auth("official-access-token")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let text = resp.text().await.unwrap();
    assert!(text.contains("gpt-6.3-astra"), "{text}");
    assert_eq!(
        probe_count.load(Ordering::SeqCst),
        1,
        "缓存有效期内不应重复探测代理（包括 /models 共享缓存）"
    );
    proxy_task.abort();
}

#[tokio::test]
async fn attempts_csv_export_prune_and_deep_healthz() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:{fake}/go/v1
    auth: bearer
    accounts:
      - name: Go-1
        api_key: bad-key
        max_concurrency: 1
      - name: Go-2
        api_key: good-key
        max_concurrency: 1
"#
    );
    let routes = r#"  m-fail:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
"#;
    let cfg = base_cfg(&providers, routes, "", "m-fail");
    let proxy = spawn_proxy(&cfg).await;
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-fail","input":"hi"})).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-tierbend-account"], "Go-2");

    let logs: Value = http().get(url(&proxy, "/api/requests?limit=5")).send().await.unwrap().json().await.unwrap();
    let row = &logs["requests"][0];
    assert_eq!(row["account"], "Go-2");
    let attempts = row["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2, "{row}");
    assert_eq!(attempts[0]["account"], "Go-1");
    assert_eq!(attempts[0]["status"], 429);
    assert_eq!(attempts[1]["account"], "Go-2");
    assert_eq!(attempts[1]["status"], 200);

    // CSV 导出包含表头、尝试链和记录
    let csv_resp = http().get(url(&proxy, "/api/requests?format=csv&limit=10")).send().await.unwrap();
    assert_eq!(csv_resp.status(), 200);
    let ct = csv_resp.headers()["content-type"].to_str().unwrap().to_string();
    assert!(ct.contains("text/csv"), "{ct}");
    let csv = csv_resp.text().await.unwrap();
    assert!(csv.contains("attempts"), "{csv}");
    assert!(csv.contains("Go-2"), "{csv}");
    assert!(csv.contains("Bad") || csv.contains("Go-1"), "{csv}");

    // 深度健康检查
    let h: Value = http().get(url(&proxy, "/healthz")).send().await.unwrap().json().await.unwrap();
    assert_eq!(h["status"], "ok");
    assert_eq!(h["db"], "ok");
    assert_eq!(h["accounts"]["total"], 2);
    assert!(h["accounts"]["enabled"].as_u64().unwrap() >= 1);
    assert!(h["live_quota_accounts"].is_number());

    // 清理接口：keep_days=1 不删新记录；非法 keep_days 报错
    let resp = http().post(url(&proxy, "/api/maintenance/prune")).json(&json!({"keep_days": 1})).send().await.unwrap();
    assert_eq!(resp.status(), 200);
    let res: Value = resp.json().await.unwrap();
    assert_eq!(res["deleted"], 0);
    let resp = http().post(url(&proxy, "/api/maintenance/prune")).json(&json!({"keep_days": 0})).send().await.unwrap();
    assert_eq!(resp.status(), 400);
}


#[tokio::test]
async fn p1_pricing_api_updates_cost_and_validates() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;

    let pricing = json!({
        "currency": "CNY",
        "currency_symbol": "¥",
        "unit": "元",
        "default": {"input_per_million": 2.0, "output_per_million": 4.0, "cache_read_per_million": 0.0, "cache_create_per_million": 0.0},
        "models": {"m-resp": {"input_per_million": 1000000.0, "output_per_million": 0.0, "cache_read_per_million": 0.0, "cache_create_per_million": 0.0}}
    });
    let resp = http().put(url(&proxy, "/api/pricing")).json(&pricing).send().await.unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let cfg_now: Value = http().get(url(&proxy, "/api/config")).send().await.unwrap().json().await.unwrap();
    assert_eq!(cfg_now["pricing_currency"], "CNY");
    assert_eq!(cfg_now["pricing_currency_symbol"], "¥");
    assert!(cfg_now.get("pricing_models").is_some());

    // m-resp：input 1000（cache 200），output 500 → 新增输入 800 × 1e6/M = 800
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-resp","input":"hi"})).await;
    assert_eq!(resp.status(), 200);
    let logs: Value = http().get(url(&proxy, "/api/requests?limit=1")).send().await.unwrap().json().await.unwrap();
    let cost = logs["requests"][0]["cost"].as_f64().unwrap();
    assert!((cost - 800.0).abs() < 1e-6, "cost={cost}");

    // 非法负单价 → 400，配置不变
    let bad = json!({"default": {"input_per_million": -1.0}});
    let resp = http().put(url(&proxy, "/api/pricing")).json(&bad).send().await.unwrap();
    assert_eq!(resp.status(), 400);
    let cfg_after: Value = http().get(url(&proxy, "/api/config")).send().await.unwrap().json().await.unwrap();
    assert_eq!(cfg_after["pricing_default"]["input_per_million"], 2.0);
    assert!(proxy.cfg_path.with_file_name("config.yaml.bak").is_file());
}


#[tokio::test]
async fn compressed_request_bodies_zstd_gzip_and_limits() {
    use std::io::Write;
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    let payload = json!({"model": "m-resp", "input": "hi"}).to_string();

    let zstd_body = zstd::stream::encode_all(payload.as_bytes(), 3).unwrap();
    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("content-type", "application/json")
        .header("content-encoding", "zstd")
        .body(zstd_body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["output"][0]["content"][0]["text"], "hello");

    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(payload.as_bytes()).unwrap();
    let gz_body = enc.finish().unwrap();
    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("content-type", "application/json")
        .header("content-encoding", "gzip")
        .body(gz_body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("content-type", "application/json")
        .header("content-encoding", "zstd")
        .body(vec![0u8, 1, 2, 3, 4])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let text = resp.text().await.unwrap();
    assert!(text.contains("invalid_content_encoding"), "{text}");

    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("content-type", "application/json")
        .header("content-encoding", "lz4")
        .body(vec![1, 2, 3])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 415);
    let text = resp.text().await.unwrap();
    assert!(text.contains("unsupported_content_encoding"), "{text}");

    let huge = json!({"model": "m-resp", "input": "a".repeat(9 * 1024 * 1024)}).to_string();
    let huge_zstd = zstd::stream::encode_all(huge.as_bytes(), 1).unwrap();
    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("content-type", "application/json")
        .header("content-encoding", "zstd")
        .body(huge_zstd)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 413);
}


#[tokio::test]
async fn aggregations_api_scoped_requests_and_agent_injection() {
    let fake = start_fake().await;
    let cfg_yaml = base_cfg(
        &providers_go_ds(fake),
        r#"  m-go:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
  m-ds:
    - {provider: ds, upstream_model: upstream-chat, priority: 1}
"#,
        "",
        "m-go",
    );
    let proxy = spawn_proxy(&cfg_yaml).await;
    let client = http();

    let agg: Value = client
        .get(url(&proxy, "/api/aggregations"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let items = agg["aggregations"].as_array().unwrap();
    assert_eq!(items[0]["id"], "all");
    assert_eq!(items[0]["builtin"], true);
    assert_eq!(items[0]["models"], serde_json::json!(["m-go", "m-ds"]));
    assert_eq!(items[0]["enabled_models"], serde_json::json!(["m-go", "m-ds"]));
    assert_eq!(items[0]["enabled_account_count"], items[0]["account_count"]);
    assert_eq!(agg["providers"].as_array().unwrap().len(), 2);

    let resp = client
        .post(url(&proxy, "/api/aggregations"))
        .json(&json!({"name": "cheap", "providers": ["ds"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let created: Value = resp.json().await.unwrap();
    assert_eq!(created["id"], "cheap");
    let readiness: Value = client
        .get(url(&proxy, "/api/aggregations"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let scoped = readiness["aggregations"]
        .as_array().unwrap()
        .iter()
        .find(|item| item["id"] == "cheap")
        .unwrap();
    assert_eq!(scoped["enabled_models"], json!(["m-ds"]));
    let ds_accounts = readiness["providers"]
        .as_array().unwrap()
        .iter()
        .find(|p| p["name"] == "ds")
        .unwrap()["accounts"]
        .as_array()
        .unwrap();
    for account in ds_accounts {
        assert_eq!(
            client
                .post(url(&proxy, &format!("/api/accounts/{}/disable", account.as_str().unwrap())))
                .send().await.unwrap().status(),
            200
        );
    }
    let readiness: Value = client
        .get(url(&proxy, "/api/agents"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let scoped = readiness["aggregations"]
        .as_array().unwrap()
        .iter()
        .find(|item| item["id"] == "cheap")
        .unwrap();
    assert_eq!(scoped["models"], json!(["m-ds"]));
    assert_eq!(scoped["enabled_models"], json!([]));
    assert_eq!(scoped["enabled_account_count"], 0);
    for account in ds_accounts {
        assert_eq!(
            client
                .post(url(&proxy, &format!("/api/accounts/{}/enable", account.as_str().unwrap())))
                .send().await.unwrap().status(),
            200
        );
    }

    let scoped_models: Value = client
        .get(url(&proxy, "/agg/cheap/v1/models"))
        .bearer_auth("test-key")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids: Vec<&str> = scoped_models["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["m-ds"]);

    let ok = http()
        .post(url(&proxy, "/agg/cheap/v1/responses"))
        .bearer_auth("test-key")
        .json(&json!({"model": "m-ds", "input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200);
    let denied = http()
        .post(url(&proxy, "/agg/cheap/v1/responses"))
        .bearer_auth("test-key")
        .json(&json!({"model": "m-go", "input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 404);
    let default_ok = post_json(&proxy, "/v1/responses", json!({"model": "m-go", "input": "hi"})).await;
    assert_eq!(default_ok.status(), 200);
    let unknown = http()
        .get(url(&proxy, "/agg/no-such/v1/models"))
        .bearer_auth("test-key")
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), 404);

    let resp = client
        .put(url(&proxy, "/api/aggregations/cheap"))
        .json(&json!({"name": "go-only", "providers": ["go"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let models: Value = client
        .get(url(&proxy, "/agg/cheap/v1/models"))
        .bearer_auth("test-key")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(models["data"][0]["id"], "m-go");

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let localappdata = tmp.path().join("local");
    let cfg_path = tmp.path().join("agg-agent.yaml");
    let agent_cfg_yaml = base_cfg(
        &providers_go_ds(fake),
        r#"  m-go:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
  m-ds:
    - {provider: ds, upstream_model: upstream-chat, priority: 1}
aggregations:
  cheap:
    name: 便宜模型
    providers: [ds]
"#,
        "",
        "m-go",
    );
    std::fs::write(&cfg_path, agent_cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("missing"))
        .with_localappdata(localappdata.clone())
        .with_appdata(tmp.path().join("roaming"))
        .with_state_path(tmp.path().join("state/agents.json"));

    runtime
        .enable_with_aggregation(&cfg, "claude-code", None, Some("cheap"))
        .unwrap();
    let cc: Value = serde_json::from_str(&std::fs::read_to_string(home.join(".claude/settings.json")).unwrap()).unwrap();
    assert_eq!(cc["env"]["ANTHROPIC_BASE_URL"], "http://127.0.0.1:0/agg/cheap");
    assert_eq!(cc["env"]["CLAUDE_CODE_SUBAGENT_MODEL"], "tb-claude-m-ds[1m]");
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
        assert_eq!(cc["env"][key], "tb-claude-m-ds[1m]", "{key} in {cc}");
    }
    assert_eq!(cc["modelPicker"]["replaceBuiltInOptions"], false);
    let cc_picker = cc["modelPicker"]["options"].as_array().unwrap();
    assert_eq!(cc_picker.len(), 1, "{cc}");
    assert_eq!(cc_picker[0]["model"], "tb-claude-m-ds[1m]");
    assert_eq!(cc_picker[0]["label"], "m-ds（ds）");
    assert_eq!(cc_picker[0]["description"], "ds · upstream-chat · 1M");
    assert_eq!(cc_picker[0]["behavesAs"], "claude-sonnet-5-5");

    runtime
        .enable_with_aggregation(&cfg, "claude-desktop", None, Some("cheap"))
        .unwrap();
    let desktop_profile = format!(
        "Claude-3p/configLibrary/{}.json",
        tierbend::agents::CLAUDE_DESKTOP_PROFILE_ID
    );
    let desktop: Value = serde_json::from_str(
        &std::fs::read_to_string(localappdata.join(&desktop_profile)).unwrap(),
    )
    .unwrap();
    assert_eq!(desktop["inferenceGatewayBaseUrl"], "http://127.0.0.1:0/agg/cheap");
    let dm = desktop["inferenceModels"].as_array().unwrap();
    // 官方 6 个模型在前 + 1 个池模型 m-ds
    assert_eq!(dm.len(), 7, "{desktop}");
    assert_eq!(dm[0]["name"], "claude-opus-5-6");
    assert_eq!(dm[5]["name"], "claude-haiku-5-5");
    assert_eq!(dm[6]["labelOverride"], "ds / m-ds");
    assert_eq!(dm[6]["name"], tierbend::agents::claude_desktop_agg_id("m-ds"));
    assert_eq!(dm[6]["supports1m"], true);
    assert_eq!(dm[6]["prefer1m"], true);

    runtime
        .enable_with_aggregation(&cfg, "antigravity", None, Some("cheap"))
        .unwrap();
    let agy: Value = serde_json::from_str(&std::fs::read_to_string(home.join(".gemini/config/config.json")).unwrap()).unwrap();
    assert_eq!(agy["gateway"]["url"], "http://127.0.0.1:0/agg/cheap");
    assert_eq!(agy["models"]["defaultModelId"], "m-ds");
    assert_eq!(agy["models"]["list"].as_array().unwrap().len(), 1);

    assert!(runtime
        .enable_with_aggregation(&cfg, "claude-code", Some("m-go"), Some("cheap"))
        .is_err());

    let resp = client
        .delete(url(&proxy, "/api/aggregations/cheap"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn subagent_header_tags_pool_request_in_request_log() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;

    // Codex 子 Agent 请求带 x-openai-subagent：应标记 subagent=1。
    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("user-agent", "codex_cli_rs/0.177.4")
        .header("x-openai-subagent", "1")
        .json(&json!({"model":"m-resp","input":"subagent hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    // 主 Agent 直接走聚合模型：无该头，subagent=0。
    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("user-agent", "codex_cli_rs/0.177.4")
        .json(&json!({"model":"m-resp","input":"main hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let db_path = proxy._tmp.path().join("test.db");
    let conn = rusqlite::Connection::open(db_path).unwrap();
    let flags: Vec<i64> = conn
        .prepare("SELECT subagent FROM requests WHERE app = 'Codex' ORDER BY id ASC")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(flags, vec![1, 0]);
}

#[tokio::test]
async fn provider_fetch_models_uses_form_or_saved_key_and_filters_non_chat() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    let admin = http();
    let base_url = format!("http://127.0.0.1:{fake}/go/v1");

    // 未填写 Key（新增供应商场景）→ 400 提示
    let resp = admin
        .post(url(&proxy, "/api/providers/fetch-models"))
        .json(&json!({"base_url": base_url, "auth": "bearer"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let body = resp.text().await.unwrap();
    assert!(body.contains("API Key"), "{body}");

    // Key 错误：上游错误体里的密钥必须脱敏，不回显给前端
    let resp = admin
        .post(url(&proxy, "/api/providers/fetch-models"))
        .json(&json!({"base_url": base_url, "auth": "bearer", "api_key": "bad-secret-key"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let body = resp.text().await.unwrap();
    assert!(!body.contains("bad-secret-key"), "{body}");
    assert!(body.contains("***"), "{body}");

    // 正确 Key：解析 data[]，过滤图片/向量等非对话模型
    let resp = admin
        .post(url(&proxy, "/api/providers/fetch-models"))
        .json(&json!({"base_url": base_url, "auth": "bearer", "api_key": "good-key-1"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    let ids: Vec<&str> = body["models"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert_eq!(ids, vec!["model-a", "model-b"]);
    assert_eq!(body["count"], 2);

    // 编辑已有供应商且表单未填新 Key：回退使用已保存账号密钥
    let resp = admin
        .post(url(&proxy, "/api/providers/fetch-models"))
        .json(&json!({"provider": "go", "account": "Go-1", "base_url": base_url, "auth": "bearer", "api_key": ""}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["count"], 2);
}

#[tokio::test]
async fn server_config_api_updates_interface_settings() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    let admin = http();

    let resp = admin
        .put(url(&proxy, "/api/config"))
        .json(&json!({
            "host": "0.0.0.0",
            "port": 16000,
            "client_key": "new-key-abc",
            "default_model": "m-chat"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["restart_required"], true);

    let saved = std::fs::read_to_string(&proxy.cfg_path).unwrap();
    assert!(saved.contains("host: 0.0.0.0"), "{saved}");
    assert!(saved.contains("port: 16000"), "{saved}");
    assert!(saved.contains("new-key-abc"), "{saved}");
    assert!(saved.contains("default_model: m-chat"), "{saved}");

    let current: Value = admin
        .get(url(&proxy, "/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(current["server"]["host"], "0.0.0.0");
    assert_eq!(current["server"]["port"], 16000);
    assert_eq!(current["server"]["client_key"], "new-key-abc");
    assert_eq!(current["server"]["default_model"], "m-chat");

    // 新 Key 立即生效；不指定模型时落到新的默认模型 m-chat（DS-1）
    let client = http_no_admin();
    let resp = client
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .json(&json!({"input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
    let resp = client
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("new-key-abc")
        .json(&json!({"input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    assert_eq!(resp.headers()["x-tierbend-account"], "DS-1");

    // 校验失败不落盘
    for bad in [
        json!({"port": 0}),
        json!({"client_key": ""}),
        json!({"default_model": "no-such-model"}),
        json!({"host": "bad host"}),
    ] {
        let resp = admin
            .put(url(&proxy, "/api/config"))
            .json(&bad)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 400, "payload={bad}");
    }
}

#[tokio::test]
async fn config_api_updates_pool_quota_hard_floor() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    let admin = http();

    // 只改硬阈值：不触发重启，立即写入 pool.quota 并热重载
    let resp = admin
        .put(url(&proxy, "/api/config"))
        .json(&json!({
            "quota_hard_floor": 0.01
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["ok"], true);
    assert_eq!(body["restart_required"], false);

    let saved = std::fs::read_to_string(&proxy.cfg_path).unwrap();
    assert!(saved.contains("hard_floor: 0.01"), "{saved}");
    assert!(!saved.contains("soft_threshold"), "{saved}");
    assert!(!saved.contains("drain_threshold"), "{saved}");
    let current: Value = admin
        .get(url(&proxy, "/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(current["pool"]["quota"]["hard_floor"], 0.01);
    assert!(current["pool"]["quota"].get("soft_threshold").is_none(), "{current}");
    let overview: Value = admin
        .get(url(&proxy, "/api/overview"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(overview["quota_policy"]["hard_floor"], 0.01);
    assert!(overview["quota_policy"].get("soft_threshold").is_none(), "{overview}");

    // 非法值（越界）→ 400 且配置不变
    for bad in [
        json!({"quota_hard_floor": 2.0}),
        json!({"quota_hard_floor": -0.1}),
    ] {
        let resp = admin
            .put(url(&proxy, "/api/config"))
            .json(&bad)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 400, "payload={bad}");
    }
    let unchanged: Value = admin
        .get(url(&proxy, "/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unchanged["pool"]["quota"]["hard_floor"], 0.01);
}

#[test]
fn store_migration_backfills_legacy_pool_requests_as_subagent() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("legacy.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        r#"CREATE TABLE requests (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            ts INTEGER NOT NULL,
            route TEXT NOT NULL DEFAULT '',
            client_protocol TEXT NOT NULL DEFAULT 'responses',
            aggregation TEXT NOT NULL DEFAULT '',
            agent TEXT NOT NULL DEFAULT '',
            app TEXT NOT NULL DEFAULT '',
            provider TEXT NOT NULL DEFAULT '',
            account TEXT NOT NULL DEFAULT '',
            upstream_model TEXT NOT NULL DEFAULT '',
            affinity_key TEXT NOT NULL DEFAULT '',
            status INTEGER NOT NULL DEFAULT 0,
            upstream_status INTEGER,
            stream INTEGER NOT NULL DEFAULT 0,
            first_token_ms INTEGER,
            duration_ms INTEGER NOT NULL DEFAULT 0,
            input_tokens INTEGER NOT NULL DEFAULT 0,
            output_tokens INTEGER NOT NULL DEFAULT 0,
            cache_read_tokens INTEGER NOT NULL DEFAULT 0,
            cache_create_tokens INTEGER NOT NULL DEFAULT 0,
            reasoning_tokens INTEGER NOT NULL DEFAULT 0,
            usage_estimated INTEGER NOT NULL DEFAULT 0,
            weighted_units REAL NOT NULL DEFAULT 0,
            new_input_tokens INTEGER NOT NULL DEFAULT 0,
            cost REAL NOT NULL DEFAULT 0,
            retries INTEGER NOT NULL DEFAULT 0,
            compact INTEGER NOT NULL DEFAULT 0,
            path TEXT NOT NULL DEFAULT '',
            error TEXT NOT NULL DEFAULT '',
            attempts_json TEXT NOT NULL DEFAULT '',
            decision TEXT NOT NULL DEFAULT ''
        );"#,
    )
    .unwrap();
    conn.execute_batch(
        r#"INSERT INTO requests (ts, route, app, provider, path, input_tokens, output_tokens)
             VALUES (100, 'gpt-6.3-astra', 'Codex', 'codex-official', 'official', 10, 5);
           INSERT INTO requests (ts, route, app, provider, path, input_tokens, output_tokens)
             VALUES (100, 'm-pool', 'Codex', 'go', 'direct', 100, 50);
           INSERT INTO requests (ts, route, app, provider, path, input_tokens, output_tokens)
             VALUES (100, 'm-chat', 'Claude Code', 'ds', 'direct', 200, 100);"#,
    )
    .unwrap();
    drop(conn);

    let store = Store::open(&db).unwrap();
    let codex = store.usage_comparison_since("Codex", 0);
    assert_eq!(codex["native_tokens"], 15, "{codex}");
    assert_eq!(codex["native_requests"], 1, "{codex}");
    assert_eq!(codex["pool_tokens"], 150, "{codex}");
    assert_eq!(codex["pool_requests"], 1, "{codex}");
    // 没有官方原生请求的应用不回填历史池内请求
    let claude = store.usage_comparison_since("Claude Code", 0);
    assert_eq!(claude["pool_tokens"], 0, "{claude}");
    // 按应用分组同样只统计迁移回填后的 Codex，且按总 token 从低到高排序。
    let by_app = store.usage_comparison_by_app_since(0);
    assert_eq!(by_app.len(), 1, "{by_app:?}");
    assert_eq!(by_app[0]["app"], "Codex", "{by_app:?}");
    assert_eq!(by_app[0]["native_tokens"], 15, "{by_app:?}");
    assert_eq!(by_app[0]["pool_tokens"], 150, "{by_app:?}");
}


#[tokio::test]
async fn config_api_updates_ui_language_and_exposes_effective_language() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    let admin = http();

    // 默认 auto：至少暴露设置、生效语言与系统语言，且页面注入语言引导
    let current: Value = admin
        .get(url(&proxy, "/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(current["language"], "auto");
    assert_eq!(current["server"]["language"], "auto");
    let effective = current["effective_language"].as_str().unwrap().to_string();
    assert!(effective == "zh" || effective == "en", "{current}");

    let index = admin
        .get(url(&proxy, "/"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(index.contains("__TIERBEND_I18N__"), "index should inject language bootstrap");
    assert!(index.contains("\"setting\":\"auto\""), "{index}");

    // 切到英语：立即写入 server.language 并更新生效语言
    let resp = admin
        .put(url(&proxy, "/api/config"))
        .json(&json!({"language": "en"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["ok"], true);
    assert_eq!(body["restart_required"], false);
    let saved = std::fs::read_to_string(&proxy.cfg_path).unwrap();
    assert!(saved.contains("language: en"), "{saved}");
    let current: Value = admin
        .get(url(&proxy, "/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(current["language"], "en");
    assert_eq!(current["effective_language"], "en");
    let overview: Value = admin
        .get(url(&proxy, "/api/overview"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(overview["effective_language"], "en");

    // 切回中文
    let resp = admin
        .put(url(&proxy, "/api/config"))
        .json(&json!({"language": "zh"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let current: Value = admin
        .get(url(&proxy, "/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(current["effective_language"], "zh");

    // 未知值回落 auto（不报错）
    let resp = admin
        .put(url(&proxy, "/api/config"))
        .json(&json!({"language": "fr"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let current: Value = admin
        .get(url(&proxy, "/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(current["language"], "auto");

    // 英文词典静态资源可访问且包含核心键
    let dict = admin
        .get(url(&proxy, "/i18n_en.json"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(dict.contains("\"供应商\": \"Providers\""), "{}", &dict[..dict.len().min(200)]);
}

// ---------------- Claude 官方透明直通 ----------------

fn write_fake_claude_credentials(home: &std::path::Path, token: &str, expires_at_ms: i64) {
    let dir = home.join(".claude");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(".credentials.json"),
        json!({
            "claudeAiOauth": {
                "accessToken": token,
                "refreshToken": "fake-refresh",
                "expiresAt": expires_at_ms,
                "scopes": ["user:inference"]
            }
        })
        .to_string(),
    )
    .unwrap();
}

fn future_ms() -> i64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    now + 3_600_000
}

fn past_ms() -> i64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    now - 3_600_000
}

#[tokio::test]
async fn claude_official_messages_forwards_with_local_token_and_logs() {
    let _lock = official_base_test_lock().lock().await;
    let fake = start_fake().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    write_fake_claude_credentials(&home, "claude-access-token", future_ms());
    let _env = ClaudeOfficialBaseEnvGuard::set(&format!("http://127.0.0.1:{fake}/official"));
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
    let proxy = spawn_proxy_with_agents(&cfg_yaml, runtime).await;
    CAPTURED_OFFICIAL_HEADERS.lock().unwrap().clear();
    let client = http();

    // 非流：200 官方 JSON 原样透传，响应头带 x-tierbend-path: official
    let resp = client
        .post(url(&proxy, "/v1/messages?beta=true"))
        .bearer_auth("test-key")
        .header("anthropic-version", "2023-06-01")
        .header("anthropic-beta", "prompt-caching-2024-07-31")
        .header("user-agent", "claude-cli/2.1.355 (external, sdk-cli)")
        .header("x-app", "cli")
        .json(&json!({
            "model": "claude-sonnet-5-5",
            "max_tokens": 64,
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    let status = resp.status();
    let body_text = resp.text().await.unwrap();
    assert_eq!(status, 200, "body={body_text}");
    let body: Value = serde_json::from_str(&body_text).unwrap();
    assert_eq!(body["type"], "message");
    assert_eq!(body["content"][0]["text"], "official-ok");
    assert_eq!(body["model"], "claude-sonnet-5-5");

    // 流式：SSE 原样透传
    let resp = client
        .post(url(&proxy, "/v1/messages"))
        .bearer_auth("test-key")
        .header("anthropic-version", "2023-06-01")
        .header("user-agent", "claude-cli/2.1.355 (external, sdk-cli)")
        .header("x-app", "cli")
        .json(&json!({
            "model": "claude-opus-5-6[1m]",
            "max_tokens": 64,
            "stream": true,
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers().get("x-tierbend-path").unwrap(), "official");
    let sse = resp.text().await.unwrap();
    assert!(sse.contains("event: message_start"), "{sse}");
    assert!(sse.contains("official-ok"), "{sse}");
    assert!(sse.contains("message_stop"), "{sse}");

    // 假上游捕获的请求头：Bearer 本机 token、beta 含 oauth-2025-04-20（保留其余 beta）、无 x-api-key
    let captured = CAPTURED_OFFICIAL_HEADERS.lock().unwrap().clone();
    assert_eq!(captured.len(), 2, "{captured:?}");
    for headers in &captured {
        assert_eq!(
            headers.get("authorization").map(String::as_str),
            Some("Bearer claude-access-token"),
            "{headers:?}"
        );
        assert!(headers.get("x-api-key").is_none(), "{headers:?}");
        let beta = headers.get("anthropic-beta").map(String::as_str).unwrap_or("");
        assert!(beta.contains("oauth-2025-04-20"), "{headers:?}");
    }
    let first_beta = captured[0].get("anthropic-beta").cloned().unwrap_or_default();
    assert!(first_beta.contains("prompt-caching-2024-07-31"), "{first_beta}");
    assert_eq!(
        captured[1].get("anthropic-version").map(String::as_str),
        Some("2023-06-01")
    );

    // 日志：provider=claude-official、path=official、account 为空、cost/weighted_units 为 0
    let db_path = proxy._tmp.path().join("test.db");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let rows: Vec<(String, String, String, String, String, f64, f64, String, i64, String, String)> = conn
        .prepare("SELECT provider, path, account, route, app, cost, weighted_units, decision, status, upstream_model, aggregation FROM requests WHERE provider = 'claude-official' ORDER BY id ASC")
        .unwrap()
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?))
        })
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].0, "claude-official");
    assert_eq!(rows[0].1, "official");
    assert_eq!(rows[0].2, "");
    assert_eq!(rows[0].3, "claude-sonnet-5-5");
    assert_eq!(rows[0].4, "Claude Code");
    assert_eq!(rows[0].5, 0.0);
    assert_eq!(rows[0].6, 0.0);
    assert!(rows[0].7.starts_with("official;network="), "{}", rows[0].7);
    assert_eq!(rows[0].8, 200);
    assert_eq!(rows[0].9, "claude-sonnet-5-5");
    // route 去掉 [1m]
    assert_eq!(rows[1].3, "claude-opus-5-6");
    assert_eq!(rows[1].4, "Claude Code");
    assert_eq!(rows[1].8, 200);
    let attempts: String = conn
        .query_row("SELECT attempts_json FROM requests WHERE provider = 'claude-official' ORDER BY id ASC LIMIT 1", [], |r| r.get(0))
        .unwrap();
    assert!(attempts.contains("\"provider\":\"claude-official\""), "{attempts}");

    // 池内账号没有被官方请求命中
    let pool_rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM requests WHERE provider NOT IN ('codex-official','claude-official')", [], |r| r.get(0))
        .unwrap();
    assert_eq!(pool_rows, 0);

    // /api/usage 的 provider 筛选与 breakdown 包含 claude-official
    drop(conn);
    let usage: Value = http()
        .get(url(&proxy, "/api/usage?range=today"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let filter_providers = usage["filters"]["providers"].as_array().unwrap();
    assert!(
        filter_providers.iter().any(|p| p == "claude-official"),
        "{filter_providers:?}"
    );
    assert!(
        filter_providers.iter().any(|p| p == "codex-official"),
        "{filter_providers:?}"
    );
    let breakdown = usage["breakdown"]["providers"].as_array().unwrap();
    assert!(
        breakdown.iter().any(|r| r["key"] == "claude-official"),
        "{breakdown:?}"
    );
    let filtered: Value = http()
        .get(url(&proxy, "/api/usage?range=today&provider=claude-official"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(filtered["summary"]["requests"], 2, "{filtered}");
}

#[tokio::test]
async fn claude_official_messages_missing_or_expired_credentials_do_not_fall_back_to_pool() {
    let _lock = official_base_test_lock().lock().await;
    let fake = start_fake().await;
    CAPTURED_OFFICIAL_HEADERS.lock().unwrap().clear();
    let _env = ClaudeOfficialBaseEnvGuard::set(&format!("http://127.0.0.1:{fake}/official"));
    for (label, credentials) in [
        ("missing", None),
        ("expired", Some(("claude-access-token", past_ms()))),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        if let Some((token, exp)) = credentials {
            write_fake_claude_credentials(&home, token, exp);
        }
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
        let proxy = spawn_proxy_with_agents(&cfg_yaml, runtime).await;

        let resp = http()
            .post(url(&proxy, "/v1/messages"))
            .bearer_auth("test-key")
            .header("anthropic-version", "2023-06-01")
            .header("user-agent", "claude-cli/2.1.355 (external, sdk-cli)")
            .header("x-app", "cli")
            .json(&json!({
                "model": "claude-sonnet-5-5",
                "max_tokens": 64,
                "messages": [{"role": "user", "content": "hi"}]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 401, "{label}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["type"], "error", "{label}: {body}");
        assert_eq!(body["error"]["type"], "authentication_error", "{label}: {body}");

        let db_path = proxy._tmp.path().join("test.db");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        // 没有命中池账号（Go-1 / DS-1）
        let pool_rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM requests WHERE provider NOT IN ('codex-official','claude-official')", [], |r| r.get(0))
            .unwrap();
        assert_eq!(pool_rows, 0, "{label}");
        let official: Vec<(String, String, String, i64)> = conn
            .prepare("SELECT provider, path, account, status FROM requests ORDER BY id ASC")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(official.len(), 1, "{label}: {official:?}");
        assert_eq!(official[0].0, "claude-official");
        assert_eq!(official[0].1, "official");
        assert_eq!(official[0].2, "");
        assert_eq!(official[0].3, 401);
    }
    // 未携带凭据时不会请求官方上游
    assert!(CAPTURED_OFFICIAL_HEADERS.lock().unwrap().is_empty());
}

#[tokio::test]
async fn claude_official_messages_non_loopback_host_is_rejected() {
    let _lock = official_base_test_lock().lock().await;
    let fake = start_fake().await;
    CAPTURED_OFFICIAL_HEADERS.lock().unwrap().clear();
    let _env = ClaudeOfficialBaseEnvGuard::set(&format!("http://127.0.0.1:{fake}/official"));
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    write_fake_claude_credentials(&home, "claude-access-token", future_ms());
    let cfg_path = tmp.path().join("config.yaml");
    let cfg_yaml = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp")
        .replace("server:\n  host: 127.0.0.1", "server:\n  host: 0.0.0.0");
    std::fs::write(&cfg_path, &cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("missing"))
        .with_localappdata(tmp.path().join("local"))
        .with_appdata(tmp.path().join("roaming"))
        .with_state_path(tmp.path().join("state/agents.json"));
    let proxy = spawn_proxy_with_agents(&cfg_yaml, runtime).await;

    let resp = http()
        .post(url(&proxy, "/v1/messages"))
        .bearer_auth("test-key")
        .json(&json!({
            "model": "claude-sonnet-5-5",
            "max_tokens": 64,
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["type"], "permission_error", "{body}");
    assert!(CAPTURED_OFFICIAL_HEADERS.lock().unwrap().is_empty());
    let db_path = proxy._tmp.path().join("test.db");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let rows: Vec<(String, String, i64)> = conn
        .prepare("SELECT provider, path, status FROM requests ORDER BY id ASC")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(rows, vec![("claude-official".to_string(), "official".to_string(), 403)]);
}
