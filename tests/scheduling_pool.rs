mod common;
use common::*;

#[tokio::test]
async fn failover_429_cools_bad_account() {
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

    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-fail","input":"hi again"})).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-tierbend-account"], "Go-2");
    let overview: Value = http()
        .get(url(&proxy, "/api/overview"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let go1 = overview["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "Go-1")
        .unwrap();
    assert_eq!(go1["state"], "cooldown", "{go1}");
}

#[tokio::test]
async fn affinity_compact_rebalance_once() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:{fake}/go/v1
    auth: bearer
    accounts:
      - name: Go-1
        api_key: good-key-1
        max_concurrency: 2
      - name: Go-2
        api_key: good-key-2
        max_concurrency: 2
      - name: Go-3
        api_key: good-key-3
        max_concurrency: 2
"#
    );
    let routes = r#"  m-ok:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
"#;
    let cfg = base_cfg(&providers, routes, "", "m-ok");
    let proxy = spawn_proxy(&cfg).await;
    let client = http();
    let send = |agent: &'static str, compact: bool| {
        let c = client.clone();
        let u = url(&proxy, "/v1/responses");
        async move {
            let mut req = c
                .post(u)
                .bearer_auth("test-key")
                .header("x-pool-agent", agent)
                .json(&json!({"model":"m-ok","input":"hi"}));
            if compact {
                req = req.header("x-pool-compact", "1");
            }
            let resp = req.send().await.unwrap();
            assert_eq!(resp.status(), 200);
            resp.headers()["x-tierbend-account"].to_str().unwrap().to_string()
        }
    };
    let a1 = send("agent-affinity", false).await;
    let a2 = send("agent-affinity", false).await;
    assert_eq!(a1, a2, "绑定应命中同一账号");
    let a3 = send("agent-affinity", true).await;
    assert_eq!(a3, a1, "压缩轮仍留在原账号");
    let a4 = send("agent-affinity", false).await;
    assert_ne!(a4, a1, "压缩后的下一条请求应一次性重排到其他账号");
    let a5 = send("agent-affinity", false).await;
    assert_eq!(a5, a4, "重排后的新绑定应保持");
}

#[tokio::test]
async fn rate_limit_overflows_to_other_account() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: rate
    wire: responses
    base_url: http://127.0.0.1:{fake}/rate/v1
    auth: bearer
    accounts:
      - name: R-1
        api_key: good-key-1
        max_concurrency: 2
        rate_limit: {{rpm: 1}}
      - name: R-2
        api_key: good-key-2
        max_concurrency: 2
"#
    );
    let routes = r#"  m-rate:
    - {provider: rate, upstream_model: upstream-ok, priority: 1}
"#;
    let cfg = base_cfg(&providers, routes, "", "m-rate");
    let proxy = spawn_proxy(&cfg).await;
    let resp1 = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("x-pool-agent", "rate-a")
        .json(&json!({"model":"m-rate","input":"hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp1.status(), 200);
    let acc1 = resp1.headers()["x-tierbend-account"].to_str().unwrap().to_string();
    let resp2 = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("x-pool-agent", "rate-b")
        .json(&json!({"model":"m-rate","input":"hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp2.status(), 200);
    let acc2 = resp2.headers()["x-tierbend-account"].to_str().unwrap().to_string();
    assert_ne!(acc1, acc2, "R-1 的 rpm 桶耗尽后应溢出到 R-2");
}

#[tokio::test]
async fn quota_affinity_then_hard_migration() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: quota
    wire: responses
    base_url: http://127.0.0.1:{fake}/quota/v1
    auth: bearer
    accounts:
      - name: Q-1
        api_key: good-key-1
        max_concurrency: 2
        quota:
          limit: 1400
          period_seconds: 604800
      - name: Q-2
        api_key: good-key-2
        max_concurrency: 2
        quota:
          limit: 1000000
          period_seconds: 604800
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
    let client = http();
    let send = |agent: &'static str| {
        let c = client.clone();
        let u = url(&proxy, "/v1/responses");
        async move {
            let resp = c
                .post(u)
                .bearer_auth("test-key")
                .header("x-pool-agent", agent)
                .json(&json!({"model":"m-quota","input":"hi"}))
                .send()
                .await
                .unwrap();
            (
                resp.status(),
                resp.headers()
                    .get("x-tierbend-account")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string(),
            )
        }
    };
    let (s1, a1) = send("quota-agent").await;
    assert_eq!(s1, 200);
    assert_eq!(a1, "Q-1");
    let (s2, a2) = send("quota-agent").await;
    assert_eq!(s2, 200);
    assert_eq!(a2, "Q-1");
    let (s3, a3) = send("quota-agent").await;
    assert_eq!(s3, 200);
    assert_eq!(a3, "Q-2");
}

#[tokio::test]
async fn progress_sync_prefers_behind_pool() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: quota
    wire: responses
    base_url: http://127.0.0.1:{fake}/quota/v1
    auth: bearer
    accounts:
      - name: P-1
        api_key: good-key-1
        max_concurrency: 2
        quota:
          limit: 1000000
          period_seconds: 604800
      - name: P-2
        api_key: good-key-2
        max_concurrency: 2
        quota:
          limit: 1000000
          period_seconds: 604800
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
    let resp1 = post_json(&proxy, "/v1/responses", json!({"model":"m-quota","input":"one"})).await;
    assert_eq!(resp1.status(), 200);
    let a1 = resp1.headers()["x-tierbend-account"].to_str().unwrap().to_string();
    let resp2 = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("x-pool-agent", "other-session")
        .json(&json!({"model":"m-quota","input":"two"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp2.status(), 200);
    let a2 = resp2.headers()["x-tierbend-account"].to_str().unwrap().to_string();
    assert_ne!(a1, a2, "相同容量下应选择进度更落后的池子");
}

#[tokio::test]
async fn quota_calibration_observe_updates_coefficient() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: quota
    wire: responses
    base_url: http://127.0.0.1:{fake}/quota/v1
    auth: bearer
    accounts:
      - name: C-1
        api_key: good-key-1
        max_concurrency: 2
        quota:
          limit: 10000
          period_seconds: 604800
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
    let resp = http()
        .post(url(&proxy, "/api/quota/observe"))
        .json(&json!({"account":"C-1","used":500.0}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["ok"], true);
    let k = body["calibration"]["k"].as_f64().unwrap();
    assert!((k - 0.5).abs() < 1e-9, "k={k}");
    let ratio = body["quota"]["used_ratio"].as_f64().unwrap();
    assert!((ratio - 0.05).abs() < 1e-9, "ratio={ratio}");
    assert_eq!(body["quota"]["calibrated"], true);
}

#[tokio::test]
async fn quota_probe_opencode_go_and_usage_breakdown() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:{fake}/go/v1
    usage_url: http://127.0.0.1:{fake}/go/v1/usage
    auth: bearer
    accounts:
      - name: Go-1
        api_key: good-key-1
        max_concurrency: 2
        quota:
          limit: 100
          period_seconds: 604800
"#
    );
    let routes = r#"  m-quota:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
"#;
    let cfg = base_cfg(&providers, routes, "", "m-quota");
    let proxy = spawn_proxy(&cfg).await;
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-quota","input":"hi"})).await;
    assert_eq!(resp.status(), 200);

    let suite: Value = http()
        .get(url(&proxy, "/api/quota"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let accounts = suite["accounts"].as_array().unwrap();
    assert_eq!(accounts.len(), 1);
    let acc = &accounts[0];
    assert_eq!(acc["name"], "Go-1");
    assert_eq!(acc["source"], "live");
    let ws = acc["windows"].as_array().unwrap();
    assert_eq!(ws.len(), 3);
    assert_eq!(ws[0]["label"], "5 小时");
    assert!((ws[0]["percent"].as_f64().unwrap() - 25.0).abs() < 1e-6);
    assert!((ws[0]["limit"].as_f64().unwrap() - 12.0).abs() < 1e-9);
    assert!((ws[0]["used"].as_f64().unwrap() - 3.0).abs() < 1e-9);
    assert!(ws[0]["reset_in_seconds"].as_i64().unwrap() > 0);
    assert_eq!(ws[2]["status"], "ok");
    assert_eq!(suite["normalized"]["available"], false);

    let usage: Value = http()
        .get(url(&proxy, "/api/usage?range=today"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bd = &usage["breakdown"];
    assert_eq!(bd["providers"][0]["key"], "go");
    assert_eq!(bd["models"][0]["key"], "m-quota");
    assert_eq!(bd["apps"][0]["key"], "Responses");
    assert_eq!(bd["providers"][0]["requests"], 1);
    assert!((bd["providers"][0]["success_rate"].as_f64().unwrap() - 1.0).abs() < 1e-9);
    assert!(bd["providers"][0]["cost"].as_f64().unwrap() > 0.0);
    assert!(bd["providers"][0].get("speed_tps").is_some());
}


#[tokio::test]
async fn live_quota_hard_account_is_skipped_by_scheduler() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: go2
    wire: responses
    base_url: http://127.0.0.1:{fake}/go2/v1
    usage_url: http://127.0.0.1:{fake}/go2/v1/usage
    auth: bearer
    accounts:
      - name: Go-A
        api_key: good-key-a
        max_concurrency: 2
  - name: go
    wire: responses
    base_url: http://127.0.0.1:{fake}/go/v1
    usage_url: http://127.0.0.1:{fake}/go/v1/usage
    auth: bearer
    accounts:
      - name: Go-B
        api_key: good-key-b
        max_concurrency: 2
"#
    );
    let routes = r#"  m-live:
    - {provider: go2, upstream_model: upstream-ok, priority: 1}
    - {provider: go, upstream_model: upstream-ok, priority: 2}
"#;
    let cfg = base_cfg(&providers, routes, "", "m-live");
    let proxy = spawn_proxy(&cfg).await;
    // go2 的实时 5 小时窗口 100% 限流 → 即使 priority 更高也必须跳过，落到 go
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-live","input":"hi"})).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-tierbend-account"], "Go-B");

    // 页面额度与调度缓存同源：go2 显示实时窗口且从中可看出已耗尽
    let quota: Value = http().get(url(&proxy, "/api/quota")).send().await.unwrap().json().await.unwrap();
    let accs = quota["accounts"].as_array().unwrap();
    let a = accs.iter().find(|a| a["name"] == "Go-A").unwrap();
    assert_eq!(a["source"], "live");
    let rolling = &a["windows"][0];
    assert_eq!(rolling["key"], "rolling");
    assert!((rolling["percent"].as_f64().unwrap() - 100.0).abs() < 1e-6);
    assert_eq!(rolling["status"], "rate-limited");
}

#[tokio::test]
async fn p1_quota_strategy_prefers_more_remaining_and_balance_adapter() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: go3
    wire: responses
    base_url: http://127.0.0.1:{fake}/go3/v1
    usage_url: http://127.0.0.1:{fake}/go3/v1/usage
    auth: bearer
    accounts:
      - name: Go-C
        api_key: good-key-c
        max_concurrency: 2
  - name: go
    wire: responses
    base_url: http://127.0.0.1:{fake}/go/v1
    usage_url: http://127.0.0.1:{fake}/go/v1/usage
    auth: bearer
    accounts:
      - name: Go-D
        api_key: good-key-d
        max_concurrency: 2
"#
    );
    let routes = r#"  m-q:
    - {provider: go3, upstream_model: upstream-ok, priority: 1}
    - {provider: go, upstream_model: upstream-ok, priority: 1}
"#;
    let cfg = base_cfg(&providers, routes, "", "m-q")
        .replace("strategy: progress", "strategy: quota");
    let proxy = spawn_proxy(&cfg).await;
    // go3 最差窗口剩余 20%，go 最差窗口剩余 60% → quota 策略选剩余更多的 go（Go-D）
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-q","input":"hi"})).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-tierbend-account"], "Go-D");
    assert!(resp.headers()["x-tierbend-reason"].to_str().unwrap().contains("strategy=quota"));

    // DeepSeek 余额适配：显式 usage_url 指向 mock 余额接口，按响应形态识别余额窗口
    let bal_providers = format!(
        r#"  - name: dsbal
    wire: chat
    base_url: http://127.0.0.1:{fake}/ds/v1
    usage_url: http://127.0.0.1:{fake}/balance
    auth: bearer
    accounts:
      - name: DS-B
        api_key: good-key-b
        max_concurrency: 2
"#
    );
    let cfg = base_cfg(&bal_providers, "  m-bal:\n    - {provider: dsbal, upstream_model: upstream-chat, priority: 1}\n", "", "m-bal");
    let proxy2 = spawn_proxy(&cfg).await;
    let quota: Value = http().get(url(&proxy2, "/api/quota")).send().await.unwrap().json().await.unwrap();
    let a = &quota["accounts"][0];
    assert_eq!(a["source"], "live", "{a}");
    let w = &a["windows"][0];
    assert_eq!(w["display"], "balance");
    assert_eq!(w["label"], "账户余额");
    assert_eq!(w["symbol"], "¥");
    assert_eq!(w["status"], "ok");
    assert!((w["balance"].as_f64().unwrap() - 12.34).abs() < 1e-9);
}

#[tokio::test]
async fn p1_key_rotation_auto_reenables_401_disabled_account() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:{fake}/go/v1
    auth: bearer
    accounts:
      - name: Go-1
        api_key: expired-key
        max_concurrency: 2
"#
    );
    let routes = r#"  m-key:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
"#;
    let cfg = base_cfg(&providers, routes, "", "m-key");
    let proxy = spawn_proxy(&cfg).await;
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-key","input":"hi"})).await;
    assert_ne!(resp.status(), 200);

    let snaps: Value = http().get(url(&proxy, "/api/overview")).send().await.unwrap().json().await.unwrap();
    let acc = snaps["accounts"].as_array().unwrap().iter().find(|a| a["name"] == "Go-1").unwrap();
    assert_eq!(acc["state"], "disabled", "{acc}");
    assert!(acc["disabled_reason"].as_str().unwrap().contains("401"), "{acc}");

    // 面板更换 Key 并保存 → 自动恢复
    let edit = json!({
        "accounts": [{"name": "Go-1", "api_key": "good-key", "max_concurrency": 2}],
    });
    let resp = http().put(url(&proxy, "/api/providers/go")).json(&edit).send().await.unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-key","input":"hi"})).await;
    assert_eq!(resp.status(), 200, "rotated key should auto-recover");
    assert_eq!(resp.headers()["x-tierbend-account"], "Go-1");
}

#[tokio::test]
async fn tiered_scheduler_uses_percent_per_day_and_weekly_fallback() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: tier-month
    wire: responses
    base_url: http://127.0.0.1:{fake}/tier/v1
    usage_url: http://127.0.0.1:{fake}/tier/usage
    auth: bearer
    accounts:
      - name: Go-A
        api_key: good-key-a
        max_concurrency: 2
      - name: Go-B
        api_key: good-key-b
        max_concurrency: 2
  - name: tier-week
    wire: responses
    base_url: http://127.0.0.1:{fake}/tier/v1
    usage_url: http://127.0.0.1:{fake}/tier/usage
    auth: bearer
    accounts:
      - name: Go-M
        api_key: good-key-m
        max_concurrency: 2
      - name: Go-W
        api_key: good-key-w
        max_concurrency: 2
"#
    );
    let routes = r#"  m-month:
    - {provider: tier-month, upstream_model: upstream-ok, priority: 1}
  m-week:
    - {provider: tier-week, upstream_model: upstream-ok, priority: 1}
"#;
    let cfg = base_cfg(&providers, routes, "", "m-month")
        .replace("strategy: progress", "strategy: tiered");
    let proxy = spawn_proxy(&cfg).await;

    // 月度层：A 剩余 50%/5d=10%/天，B 剩余 70%/10d=7%/天 → 选 A（旧 quota 会选 B）
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-month","input":"hi"})).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-tierbend-account"], "Go-A");
    let reason = resp.headers()["x-tierbend-reason"].to_str().unwrap();
    assert!(reason.contains("strategy=tiered"), "{reason}");
    assert!(reason.contains("tier=M"), "{reason}");
    assert!(reason.contains("score="), "{reason}");

    // 周度层：Go-M 月窗口耗尽排除，Go-W 无月窗口但有周窗口 → 自动落到 W 层
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-week","input":"hi"})).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-tierbend-account"], "Go-W");
    let reason = resp.headers()["x-tierbend-reason"].to_str().unwrap();
    assert!(reason.contains("strategy=tiered"), "{reason}");
    assert!(reason.contains("tier=W"), "{reason}");
}

#[tokio::test]
async fn tiered_scheduler_prefers_less_over_progress_over_fresh_account() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: tier-prog
    wire: responses
    base_url: http://127.0.0.1:{fake}/tier/v1
    usage_url: http://127.0.0.1:{fake}/tier/usage
    auth: bearer
    accounts:
      - name: Go-New
        api_key: good-key-new
        max_concurrency: 2
      - name: Go-Ahead
        api_key: good-key-ahead
        max_concurrency: 2
"#
    );
    let routes = "  m-prog:
    - {provider: tier-prog, upstream_model: upstream-ok, priority: 1}
";
    let cfg = base_cfg(&providers, routes, "", "m-prog")
        .replace("strategy: progress", "strategy: tiered");
    let proxy = spawn_proxy(&cfg).await;
    // 新账号剩余更多、天数更多（旧算法按 剩余%/天 会选 Go-New），
    // 但按「超出时间进度越小 / 剩余相对时间越大」应选 Go-Ahead（超出进度 +12% < +29%）。
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-prog","input":"hi"})).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-tierbend-account"], "Go-Ahead");
    let reason = resp.headers()["x-tierbend-reason"].to_str().unwrap();
    assert!(reason.contains("strategy=tiered"), "{reason}");
    assert!(reason.contains("score="), "{reason}");
}

#[tokio::test]
async fn quota_live_cache_throttles_and_manual_refresh_forces_probe() {
    let hits = Arc::new(AtomicUsize::new(0));
    let h = Arc::clone(&hits);
    let app = Router::new().route(
        "/v1/usage",
        get(move || {
            let hits = Arc::clone(&h);
            async move {
                let hit = hits.fetch_add(1, Ordering::SeqCst) + 1;
                let now = chrono::Utc::now().timestamp();
                Json(json!({
                    "usage": {
                        "rolling": {"percent": 20, "status": "ok", "resetsAt": now + 3 * 3600},
                        "weekly": {"percent": 20, "status": "ok", "resetsAt": now + 5 * 86400},
                        "monthly": {"percent": 20 + hit * 10, "status": "ok", "resetsAt": now + 10 * 86400}
                    }
                }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let providers = format!(
        r#"  - name: cache-go
    wire: responses
    base_url: http://127.0.0.1:{port}/v1
    usage_url: http://127.0.0.1:{port}/v1/usage
    auth: bearer
    accounts:
      - name: Cache-1
        api_key: good-key
        max_concurrency: 2
"#
    );
    let yaml = format!(
        "{}\nquota_live:\n  base_ttl_seconds: 300\n  urgent_ttl_seconds: 300\n  min_probe_interval_seconds: 0\n  probes_per_minute: 50\n",
        base_cfg(&providers, "  m-cache:\n    - {provider: cache-go, upstream_model: upstream-ok, priority: 1}\n", "", "m-cache")
    );
    let proxy = spawn_proxy(&yaml).await;

    let q1: Value = http().get(url(&proxy, "/api/quota")).send().await.unwrap().json().await.unwrap();
    assert_eq!(q1["accounts"][0]["source"], "live");
    assert_eq!(q1["accounts"][0]["windows"].as_array().unwrap().len(), 3);
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // 5 分钟内再次打开页面：命中缓存，不额外请求上游
    let q2: Value = http().get(url(&proxy, "/api/quota")).send().await.unwrap().json().await.unwrap();
    assert_eq!(q2["accounts"][0]["source"], "live");
    assert_eq!(hits.load(Ordering::SeqCst), 1, "cached snapshot must not trigger another probe");

    // 手动刷新 ?refresh=1：强制探测一次
    let q3: Value = http()
        .get(url(&proxy, "/api/quota?refresh=1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(q3["accounts"][0]["source"], "live");
    assert_eq!(hits.load(Ordering::SeqCst), 2, "manual refresh must force one probe");

    // 额度历史时间序列：按所选窗口/时间轴返回每个时间桶池均已用百分比与各 API 贡献占比
    let hist: Value = http()
        .get(url(&proxy, "/api/quota/history?window=monthly&axis=month"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hist["window"], "monthly");
    assert_eq!(hist["axis"], "month");
    // 时间轴按最早样本桶靠左对齐：只有当前桶附近有样本时不再输出前 29 个空桶
    let hist_points = hist["points"].as_array().unwrap();
    assert!(hist_points.len() < 30, "earliest sample anchors the timeline: {}", hist_points.len());
    assert_eq!(hist["start_ts"].as_i64().unwrap() % 86_400, 0);
    assert_eq!(hist_points[0]["ts"].as_i64().unwrap(), hist["start_ts"].as_i64().unwrap());
    assert_eq!(
        hist_points[hist_points.len() - 1]["ts"].as_i64().unwrap() + 86_400,
        hist["end_ts"].as_i64().unwrap()
    );
    let base = hist["baseline_per_hour"].as_f64().unwrap();
    assert!((base - 100.0 / (30.0 * 24.0)).abs() < 1e-9);
    assert_eq!(hist["bucket_seconds"], 86_400);
    let active: Vec<&Value> = hist_points
        .iter()
        .filter(|p| p["total"].as_f64().unwrap_or(0.0) > 0.0)
        .collect();
    assert_eq!(active.len(), 1, "only the current bucket has consumption delta");
    // 两次探测 monthly 30% -> 40%，桶内实际消耗差值为 10%
    assert!((active[0]["total"].as_f64().unwrap() - 10.0).abs() < 1e-6);
    assert_eq!(active[0]["accounts"][0]["name"], "Cache-1");
    assert!((active[0]["accounts"][0]["consumed"].as_f64().unwrap() - 10.0).abs() < 1e-6);

    // 资源池进度：实际用量 / 标准用量（理论日均 × 使用时间）；月度按 reset_at 自然月周期修正
    let progress = hist["progress"].as_array().unwrap();
    assert_eq!(progress.len(), 1);
    let actual = progress[0]["actual"].as_f64().unwrap();
    let standard = progress[0]["standard"].as_f64().unwrap();
    assert!((actual - 40.0).abs() < 1e-6, "actual={actual}");
    assert!(standard > 60.0 && standard < 72.0, "standard={standard}");
    let ratio = progress[0]["progress"].as_f64().unwrap();
    assert!((ratio - actual / standard * 100.0).abs() < 1e-4, "ratio={ratio}");

    // 耗尽预测：最近 1 小时内 30%→40% 的近期日均速度决定耗尽时间，不再用周期初始日均
    let forecast = &hist["forecast"];
    assert!(forecast["avg_daily_usage"].as_f64().unwrap() > 0.0, "forecast={forecast}");
    assert!(forecast["days_left"].as_f64().unwrap() > 0.0, "forecast={forecast}");
    assert!(forecast["depletion_at"].as_i64().unwrap() > hist["generated_at"].as_i64().unwrap());
    assert!(forecast["earliest_reset_at"].as_i64().unwrap() > hist["generated_at"].as_i64().unwrap());

    // 进度参考图：纵轴进度（已用 ÷ 时间进度），近期速度外推且单账号封顶 100%
    let pc = &hist["progress_chart"];
    assert!(pc["progress_pct"].as_f64().unwrap() > 0.0 && pc["progress_pct"].as_f64().unwrap() < 100.0, "{pc}");
    assert!(pc["time_progress_pct"].as_f64().unwrap() > 60.0, "{pc}");
    assert!(pc["used_pct"].as_f64().unwrap() > 39.5, "{pc}");
    let hist_arr = pc["history"].as_array().unwrap();
    assert!(hist_arr.last().unwrap()["progress_pct"].as_f64().is_some(), "{pc}");
    let fc_arr = pc["forecast"].as_array().unwrap();
    assert!(fc_arr.last().unwrap()["progress_pct"].as_f64().is_some(), "{pc}");
    assert!(fc_arr.last().unwrap()["used_pct"].as_f64().unwrap() <= 100.0, "{pc}");

    let bad = http()
        .get(url(&proxy, "/api/quota/history?window=monthly&axis=bad"))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);
}

#[tokio::test]
async fn quota_history_left_aligns_earliest_bucket_and_computes_progress_ratio() {
    let providers = r#"  - name: hist-go
    wire: responses
    base_url: http://127.0.0.1:1/v1
    auth: bearer
    accounts:
      - name: Calc-1
        api_key: good-key
        max_concurrency: 2
"#;
    let yaml = base_cfg(
        providers,
        "  m-hist:\n    - {provider: hist-go, upstream_model: upstream-ok, priority: 1}\n",
        "",
        "m-hist",
    );
    let proxy = spawn_proxy(&yaml).await;
    let db = proxy._tmp.path().join("test.db");
    let store = Store::open(&db).unwrap();
    let now = chrono::Utc::now().timestamp();
    let today = now / 86_400 * 86_400;
    let day1 = today - 2 * 86_400 + 3600;
    let day2 = day1 + 86_400;
    let period = 30 * 86_400;
    // 第 1 天：周期已过 3 天（标准 10%），实际已用 15% → 进度 150%
    store.add_live_quota_sample("Calc-1", "monthly", 15.0, Some(day1 + period - 3 * 86_400), period, day1);
    // 第 2 天：同一周期已过 4 天（标准 13.333%），实际已用 20% → 进度 150%
    store.add_live_quota_sample("Calc-1", "monthly", 20.0, Some(day1 + period - 3 * 86_400), period, day2);

    let hist: Value = http()
        .get(url(&proxy, "/api/quota/history?window=monthly&axis=month"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let start_ts = hist["start_ts"].as_i64().unwrap();
    let last_end = hist["end_ts"].as_i64().unwrap();
    assert_eq!(start_ts, today - 2 * 86_400, "earliest sample bucket is the first slot");
    let points = hist["points"].as_array().unwrap();
    assert_eq!(points.len(), 3, "three day buckets from earliest sample to today");
    assert_eq!(points[0]["ts"].as_i64().unwrap(), start_ts);
    // 首个样本只作为基准（无差值），第二个样本给出桶内差值 20-15=5
    assert_eq!(points[0]["total"].as_f64().unwrap(), 0.0);
    assert_eq!(points[1]["total"].as_f64().unwrap(), 5.0);
    assert_eq!(points[2]["ts"].as_i64().unwrap() + 86_400, last_end);

    let progress = hist["progress"].as_array().unwrap();
    assert_eq!(progress.len(), 2);
    assert_eq!(progress[0]["ts"].as_i64().unwrap(), start_ts);
    assert!((progress[0]["actual"].as_f64().unwrap() - 15.0).abs() < 1e-6);
    assert!((progress[0]["standard"].as_f64().unwrap() - 10.0).abs() < 1e-6);
    assert!((progress[0]["progress"].as_f64().unwrap() - 150.0).abs() < 1e-6);
    assert_eq!(progress[1]["ts"].as_i64().unwrap(), start_ts + 86_400);
    assert!((progress[1]["actual"].as_f64().unwrap() - 20.0).abs() < 1e-6);
    assert!((progress[1]["standard"].as_f64().unwrap() - 4.0 / 30.0 * 100.0).abs() < 1e-6);
    assert!((progress[1]["progress"].as_f64().unwrap() - 150.0).abs() < 1e-6);

    // 最新桶：已过 4 天，实际 20% → 平均每日 5%；剩余 80% → 16 天后耗尽；最早重置为当前周期 reset_at
    let forecast = &hist["forecast"];
    assert!((forecast["avg_daily_usage"].as_f64().unwrap() - 5.0).abs() < 1e-6, "{forecast}");
    assert!((forecast["days_left"].as_f64().unwrap() - 16.0).abs() < 1e-6, "{forecast}");
    let expected_reset = day1 + period - 3 * 86_400;
    assert_eq!(forecast["earliest_reset_at"].as_i64().unwrap(), expected_reset, "{forecast}");
    assert_eq!(
        forecast["depletion_at"].as_i64().unwrap(),
        now + 16 * 86_400,
        "{forecast}"
    );

    // 进度参考图数据：历史池均已用曲线 + 线性预测 + 逐账号明细
    let pc = &hist["progress_chart"];
    let hist_pts = pc["history"].as_array().unwrap();
    assert!(hist_pts.len() >= 2, "{pc}");
    assert_eq!(hist_pts.last().unwrap()["ts"].as_i64().unwrap(), now);
    assert!((pc["used_pct"].as_f64().unwrap() - 20.0).abs() < 1e-6, "{pc}");
    // 两次样本跨 24 小时 15%→20%：近期日均 5%/天；剩余 80% → 16 天满额，预测在续费日封顶 100%
    assert!((pc["daily_pct"].as_f64().unwrap() - 5.0).abs() < 0.1, "{pc}");
    assert!((pc["days_left"].as_f64().unwrap() - 16.0).abs() < 0.1, "{pc}");
    assert!(pc["progress_pct"].as_f64().is_some(), "{pc}");
    assert!(pc["time_progress_pct"].as_f64().is_some(), "{pc}");
    let fc = pc["forecast"].as_array().unwrap();
    assert!(fc.len() >= 2, "{pc}");
    assert_eq!(fc.last().unwrap()["ts"].as_i64().unwrap(), expected_reset);
    let accs = pc["accounts"].as_array().unwrap();
    assert_eq!(accs.len(), 1);
    assert_eq!(accs[0]["name"], "Calc-1");
    assert!((accs[0]["projected_at_reset_pct"].as_f64().unwrap() - 100.0).abs() < 0.2, "{pc}");
    assert!(accs[0]["excess_pct"].as_f64().is_some(), "{pc}");
}

#[tokio::test]
async fn concurrency_slot_is_soft_cap_and_overflows_when_all_busy() {
    use std::sync::Mutex as StdMutex;
    use tokio::sync::Barrier;

    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let barrier = Arc::new(Barrier::new(2));
    let hits = Arc::new(StdMutex::new(0usize));
    let active_h = Arc::clone(&active);
    let peak_h = Arc::clone(&peak);
    let barrier_h = Arc::clone(&barrier);
    let hits_h = Arc::clone(&hits);
    let app = Router::new().route(
        "/v1/responses",
        post(move |Json(body): Json<Value>| {
            let active = Arc::clone(&active_h);
            let peak = Arc::clone(&peak_h);
            let barrier = Arc::clone(&barrier_h);
            let hits = Arc::clone(&hits_h);
            async move {
                *hits.lock().unwrap() += 1;
                let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(cur, Ordering::SeqCst);
                let _ = tokio::time::timeout(std::time::Duration::from_secs(3), barrier.wait()).await;
                active.fetch_sub(1, Ordering::SeqCst);
                let model = body.get("model").and_then(|v| v.as_str()).unwrap_or("m");
                Json(json!({
                    "id": "resp_soft_cap",
                    "object": "response",
                    "status": "completed",
                    "model": model,
                    "output": [{"type":"message","role":"assistant","content":[{"type":"output_text","text":"soft-cap-ok"}]}],
                    "usage": responses_usage_for(model)
                }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let providers = format!(
        r#"  - name: cap
    wire: responses
    base_url: http://127.0.0.1:{port}/v1
    auth: bearer
    accounts:
      - name: Cap-1
        api_key: good-key
        max_concurrency: 1
"#
    );
    let cfg = base_cfg(
        &providers,
        "  m-cap:
    - {provider: cap, upstream_model: upstream-ok, priority: 1}
",
        "",
        "m-cap",
    );
    let proxy = spawn_proxy(&cfg).await;
    let client = http();
    let send = |agent: &'static str| {
        let c = client.clone();
        let u = url(&proxy, "/v1/responses");
        async move {
            c.post(u)
                .bearer_auth("test-key")
                .header("x-pool-agent", agent)
                .json(&json!({"model":"m-cap","input":"hi"}))
                .send()
                .await
                .unwrap()
        }
    };
    // 软上限 1，只有 1 个账号；两个请求同时进入，第二个必须在首个仍在途时溢出并发而非排队。
    let (r1, r2) = tokio::join!(send("cap-a"), send("cap-b"));
    let s1 = r1.status();
    let reason1 = r1.headers().get("x-tierbend-reason").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let s2 = r2.status();
    let reason2 = r2.headers().get("x-tierbend-reason").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    assert_eq!(s1, 200, "r1={}", r1.text().await.unwrap());
    assert_eq!(s2, 200, "r2={}", r2.text().await.unwrap());
    assert_eq!(peak.load(Ordering::SeqCst), 2, "并发槽位应是软上限：全满时仍可超发");
    assert_eq!(*hits.lock().unwrap(), 2);
    assert!(
        reason1.contains("soft_cap=overflow") || reason2.contains("soft_cap=overflow"),
        "至少一个请求应在全忙时溢出并发: {reason1:?} {reason2:?}"
    );
    // 槽位空闲后下一次请求正常占用，不应标记 overflow。
    let r3 = send("cap-c").await;
    let s3 = r3.status();
    let reason3 = r3.headers().get("x-tierbend-reason").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    assert_eq!(s3, 200, "r3={}", r3.text().await.unwrap());
    assert!(!reason3.contains("soft_cap=overflow"), "空闲槽位不应溢出: {reason3}");
}

#[tokio::test]
async fn error_classification_distinguishes_rate_limit_quota_and_billing() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: rl
    wire: responses
    base_url: http://127.0.0.1:{fake}/rl/v1
    auth: bearer
    accounts:
      - name: RL-1
        api_key: good-key
        max_concurrency: 2
  - name: bill
    wire: responses
    base_url: http://127.0.0.1:{fake}/bill/v1
    auth: bearer
    accounts:
      - name: BILL-1
        api_key: good-key
        max_concurrency: 2
  - name: go
    wire: responses
    base_url: http://127.0.0.1:{fake}/go/v1
    auth: bearer
    accounts:
      - name: Q-1
        api_key: bad-key
        max_concurrency: 2
"#
    );
    let routes = r#"  m-rl:
    - {provider: rl, upstream_model: upstream-ok, priority: 1}
  m-bill:
    - {provider: bill, upstream_model: upstream-ok, priority: 1}
  m-quota:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
"#;
    let cfg = base_cfg(&providers, routes, "", "m-rl");
    let proxy = spawn_proxy(&cfg).await;

    for (model, account) in [("m-rl", "RL-1"), ("m-bill", "BILL-1"), ("m-quota", "Q-1")] {
        let resp = post_json(&proxy, "/v1/responses", json!({"model": model, "input": "hi"})).await;
        assert_ne!(resp.status(), 200, "{model}");
        let overview: Value = http()
            .get(url(&proxy, "/api/overview"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let acc = overview["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["name"] == account)
            .unwrap_or_else(|| panic!("missing account {account}: {overview}"));
        let reason = acc["cooldown_reason"].as_str().unwrap_or("");
        match model {
            "m-rl" => assert!(reason.contains("瞬时限流"), "{account}: {acc}"),
            "m-bill" => assert!(reason.contains("余额"), "{account}: {acc}"),
            _ => assert!(reason.contains("额度"), "{account}: {acc}"),
        }
    }
}

#[tokio::test]
async fn official_quota_api_returns_codex_and_claude_with_comparison_and_log_models() {
    let _serial = official_base_test_lock().lock().await;
    let fake = start_fake().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    std::fs::write(
        home.join(".claude/.credentials.json"),
        r#"{"claudeAiOauth":{"accessToken":"claude-token","expiresAt":4102444800000,"refreshToken":"r","subscriptionType":"max"}}"#,
    )
    .unwrap();
    std::fs::write(
        home.join(".claude.json"),
        r#"{"oauthAccount":{"accountUuid":"acc-1","planDisplayName":"Claude Max"}}"#,
    )
    .unwrap();
    std::fs::write(
        home.join(".codex/auth.json"),
        r#"{"auth_mode":"chatgpt","tokens":{"access_token":"official-access-token","account_id":"acct-123"}}"#,
    )
    .unwrap();
    let cfg_yaml = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let cfg_path = tmp.path().join("config.yaml");
    std::fs::write(&cfg_path, &cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("missing"))
        .with_localappdata(tmp.path().join("local"))
        .with_appdata(tmp.path().join("roaming"))
        .with_state_path(tmp.path().join("state/agents.json"));
    let proxy = spawn_proxy_with_agents(&cfg_yaml, runtime).await;
    let _env = EnvVarsGuard::set(&[
        (
            "TIERBEND_CLAUDE_USAGE_URL",
            format!("http://127.0.0.1:{fake}/claude-usage"),
        ),
        (
            "TIERBEND_CODEX_USAGE_URL",
            format!("http://127.0.0.1:{fake}/codex-usage"),
        ),
        (
            "TIERBEND_CODEX_RESET_CREDITS_URL",
            format!("http://127.0.0.1:{fake}/codex-reset-credits"),
        ),
    ]);
    let now = tierbend::store::now_ts();
    let db_path = proxy._tmp.path().join("test.db");
    let store = Store::open(&db_path).unwrap();
    // 主 Agent 官方模型
    seed_request(&store, &db_path, now - 30, "gpt-6.3-astra", "codex-official", "Codex", "official", false, 100, 50);
    // 子 Agent 聚合模型（Tierbend 模式计入聚合接口用量）
    seed_request(&store, &db_path, now - 60, "m-resp", "go", "Codex", "direct", true, 1000, 500);
    // 主 Agent 直接使用聚合模型（不计入聚合接口用量）
    seed_request(&store, &db_path, now - 55, "m-main", "go", "Codex", "direct", false, 4000, 1000);
    // 子 Agent 使用官方模型（不计入主 Agent 官方原生用量）
    seed_request(&store, &db_path, now - 50, "gpt-sub", "codex-official", "Codex", "official", true, 40, 40);
    seed_request(&store, &db_path, now - 8 * 86_400, "gpt-old", "codex-official", "Codex", "official", false, 10, 5);
    seed_request(&store, &db_path, now - 90, "gpt-6.3-mini", "codex-official", "Codex", "official", false, 20, 10);
    seed_request(&store, &db_path, now - 120, "m-chat", "ds", "Claude Code", "direct", true, 200, 100);
    // Claude 官方直通：Claude Desktop 主 Agent 走官方由 claude-official 记录；Claude Code 主 Agent 官方也可计入
    seed_request(&store, &db_path, now - 110, "claude-sonnet-5-5", "claude-official", "Claude Desktop", "official", false, 30, 20);
    seed_request(&store, &db_path, now - 100, "claude-opus-5-6", "claude-official", "Claude Code", "official", false, 40, 10);

    let payload: Value = http()
        .get(url(&proxy, "/api/official-quota"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let items = payload["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{payload}");
    let codex = &items[0];
    assert_eq!(codex["tool"], "codex");
    assert_eq!(codex["label"], "ChatGPT");
    assert_eq!(codex["success"], true, "{codex}");
    assert_eq!(codex["plan_name"], "Plus");
    assert_eq!(codex["credits_balance"], 62500.0);
    let cw = codex["windows"].as_array().unwrap();
    assert_eq!(cw.len(), 2, "{codex}");
    assert_eq!(cw[0]["key"], "rolling");
    assert_eq!(cw[0]["percent"], 17.0);
    assert_eq!(cw[1]["key"], "weekly");
    assert_eq!(cw[1]["percent"], 55.0);
    let reset = &codex["reset_credits"]["expires_at"];
    assert_eq!(reset.as_array().unwrap().len(), 1, "{codex}");
    let cc = &codex["comparison"];
    assert_eq!(cc["native_tokens"], 180, "{cc}");
    assert_eq!(cc["native_requests"], 2, "{cc}");
    assert_eq!(cc["pool_tokens"], 1500, "{cc}");
    assert_eq!(cc["saved_tokens"], 1500, "{cc}");

    let claude = &items[1];
    assert_eq!(claude["tool"], "claude");
    assert_eq!(claude["label"], "Claude Code");
    assert_eq!(claude["success"], true, "{claude}");
    assert_eq!(claude["plan_name"], "Claude Max");
    assert_eq!(claude["extra_usage"]["used_credits"], 3.5);
    assert_eq!(claude["extra_usage"]["monthly_limit"], 50.0);
    let clw = claude["windows"].as_array().unwrap();
    let names: Vec<&str> = clw
        .iter()
        .filter_map(|w| w["name"].as_str())
        .collect();
    assert!(names.contains(&"five_hour") && names.contains(&"seven_day_opus"), "{claude}");
    let cl = &claude["comparison"];
    // Claude Code + Claude Desktop 合并：Claude Code 官方 50 + Claude Desktop 官方 50
    assert_eq!(cl["native_tokens"], 100, "{cl}");
    assert_eq!(cl["native_requests"], 2, "{cl}");
    assert_eq!(cl["pool_tokens"], 300, "{cl}");
    assert_eq!(cl["saved_tokens"], 300, "{cl}");

    // Tierbend 模式按 Agent 分组的 5 小时 / 日 / 周 / 月窗口：按总 token 从低到高排序，
    // 主 Agent 直接走聚合的请求与子 Agent 走官方的请求都不计入。
    let tu = &payload["tierbend_usage"];
    for key in ["5h", "day", "week"] {
        let agents = tu[key]["agents"].as_array().unwrap();
        assert_eq!(agents.len(), 3, "{tu}");
        assert_eq!(agents[0]["app"], "Claude Desktop", "{tu}");
        assert_eq!(agents[0]["native_tokens"], 50, "{tu}");
        assert_eq!(agents[1]["app"], "Claude Code", "{tu}");
        assert_eq!(agents[1]["native_tokens"], 50, "{tu}");
        assert_eq!(agents[1]["pool_tokens"], 300, "{tu}");
        assert_eq!(agents[2]["app"], "Codex", "{tu}");
        assert_eq!(agents[2]["native_tokens"], 180, "{tu}");
        assert_eq!(agents[2]["pool_tokens"], 1500, "{tu}");
        assert_eq!(agents[2]["native_requests"], 2, "{tu}");
    }
    let month_agents = tu["month"]["agents"].as_array().unwrap();
    assert_eq!(month_agents.len(), 3, "{tu}");
    assert_eq!(month_agents[0]["app"], "Claude Desktop", "{tu}");
    assert_eq!(month_agents[1]["app"], "Claude Code", "{tu}");
    assert_eq!(month_agents[2]["app"], "Codex", "{tu}");
    assert_eq!(month_agents[2]["native_tokens"], 195, "{tu}");
    assert_eq!(month_agents[2]["pool_tokens"], 1500, "{tu}");

    // OAuth-only 预设（例如 GitHub Copilot）不进入添加供应商页面。
    let presets: Value = http()
        .get(url(&proxy, "/api/presets"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let preset_list = presets["presets"].as_array().unwrap();
    assert!(
        preset_list
            .iter()
            .all(|p| p["quota"]["kind"] != "official_login_only"),
        "presets={presets}"
    );
    assert!(
        preset_list.iter().all(|p| p["name"] != "GitHub Copilot"),
        "presets={presets}"
    );

    // 模型筛选：从最近一周日志补齐，官方模型只在对应 Agent / 供应商下出现。
    let usage_codex: Value = http()
        .get(url(&proxy, "/api/usage?range=7d&app=Codex"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let codex_models: Vec<&str> = usage_codex["filters"]["models"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(codex_models.contains(&"m-resp"), "{codex_models:?}");
    assert!(codex_models.contains(&"gpt-6.3-astra"), "{codex_models:?}");
    assert!(codex_models.contains(&"gpt-6.3-mini"), "{codex_models:?}");
    assert!(!codex_models.contains(&"gpt-old"), "older than 7d excluded: {codex_models:?}");
    assert!(!codex_models.contains(&"m-chat"), "other app models excluded: {codex_models:?}");

    let usage_official: Value = http()
        .get(url(
            &proxy,
            "/api/usage?range=7d&app=Codex&provider=codex-official",
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let official_models: Vec<&str> = usage_official["filters"]["models"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(official_models.contains(&"gpt-6.3-astra"), "{official_models:?}");
    assert!(!official_models.contains(&"m-resp"), "{official_models:?}");

    let usage_claude: Value = http()
        .get(url(&proxy, "/api/usage?range=7d&app=Claude%20Code"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let claude_models: Vec<&str> = usage_claude["filters"]["models"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(claude_models.contains(&"m-chat"), "{claude_models:?}");
    assert!(!claude_models.contains(&"gpt-6.3-astra"), "{claude_models:?}");
}

#[test]
fn tierbend_usage_windows_include_time_series_points() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("series.db");
    let store = Store::open(&db).unwrap();
    let now = 1_800_000_000_i64;
    let hour_end = ((now / 3600) + 1) * 3600;
    let start = hour_end - 5 * 3600;
    // 5 小时窗口第 0 桶：Codex 官方原生 + Claude Code 聚合子 Agent
    seed_request(&store, &db, start + 60, "gpt-6.3-astra", "codex-official", "Codex", "official", false, 100, 50);
    seed_request(&store, &db, start + 120, "m-chat", "ds", "Claude Code", "direct", true, 200, 100);
    // 第 2 桶：Codex 聚合子 Agent
    seed_request(&store, &db, start + 2 * 3600 + 30, "m-resp", "go", "Codex", "direct", true, 400, 200);
    // 6 小时前：在 5 小时窗口外、日窗口内（第 18 桶）
    seed_request(&store, &db, start - 3600, "gpt-old", "codex-official", "Codex", "official", false, 20, 10);
    // 主 Agent 直接走聚合 / 子 Agent 走官方都不计入
    seed_request(&store, &db, start + 90, "m-main", "go", "Codex", "direct", false, 900, 100);
    seed_request(&store, &db, start + 95, "gpt-sub", "codex-official", "Codex", "official", true, 90, 10);

    let tu = tierbend::official_quota::tierbend_usage_windows(&store, now);
    let five = &tu["5h"];
    assert_eq!(five["bucket_seconds"], 3600, "{five}");
    assert_eq!(five["start_ts"], start, "{five}");
    assert_eq!(five["end_ts"], hour_end, "{five}");
    let pts = five["points"].as_array().unwrap();
    assert_eq!(pts.len(), 5, "{five}");
    assert_eq!(pts[0]["native_tokens"], 150, "{five}");
    assert_eq!(pts[0]["pool_tokens"], 300, "{five}");
    assert_eq!(pts[0]["agents"]["Codex"]["native_tokens"], 150, "{five}");
    assert_eq!(pts[0]["agents"]["Claude Code"]["pool_tokens"], 300, "{five}");
    assert_eq!(pts[1]["native_tokens"], 0, "{five}");
    assert_eq!(pts[1]["pool_tokens"], 0, "{five}");
    assert_eq!(pts[2]["native_tokens"], 0, "{five}");
    assert_eq!(pts[2]["pool_tokens"], 600, "{five}");
    assert_eq!(pts[2]["agents"]["Codex"]["pool_tokens"], 600, "{five}");
    assert_eq!(pts[2]["agents"]["Codex"]["pool_requests"], 1, "{five}");
    let agents = five["agents"].as_array().unwrap();
    assert_eq!(agents.len(), 2, "{five}");
    assert_eq!(agents[0]["app"], "Claude Code", "{five}");
    assert_eq!(agents[1]["app"], "Codex", "{five}");
    assert_eq!(agents[1]["native_tokens"], 150, "{five}");
    assert_eq!(agents[1]["pool_tokens"], 600, "{five}");

    let day = &tu["day"];
    assert_eq!(day["bucket_seconds"], 3600, "{day}");
    let day_pts = day["points"].as_array().unwrap();
    assert_eq!(day_pts.len(), 24, "{day}");
    assert_eq!(day_pts[18]["native_tokens"], 30, "{day}");
    assert_eq!(day_pts[18]["agents"]["Codex"]["native_tokens"], 30, "{day}");

    let week = &tu["week"];
    assert_eq!(week["bucket_seconds"], 86_400, "{week}");
    assert_eq!(week["points"].as_array().unwrap().len(), 7, "{week}");
    let month = &tu["month"];
    assert_eq!(month["bucket_seconds"], 86_400, "{month}");
    assert_eq!(month["points"].as_array().unwrap().len(), 30, "{month}");
}

#[tokio::test]
async fn codex_official_requests_forward_directly_and_pool_models_schedule() {
    let _env_lock = official_base_test_lock().lock().await;
    let fake = start_fake().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    std::fs::write(
        home.join(".codex/auth.json"),
        r#"{"auth_mode":"chatgpt","tokens":{"access_token":"official-access-token","account_id":"acct-123","refresh_token":"r"}}"#,
    )
    .unwrap();
    let cfg_yaml = base_cfg(
        &providers_go_ds(fake),
        r#"  m-pool:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
"#,
        "",
        "m-pool",
    );
    let path = tmp.path().join("cfg.yaml");
    std::fs::write(&path, &cfg_yaml).unwrap();
    let cfg = config::load(&path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("agents-missing"))
        .with_state_path(tmp.path().join("state/agents.json"));
    let proxy = spawn_proxy_with_agents(&cfg_yaml, runtime).await;
    std::env::set_var(
        "TIERBEND_CODEX_OFFICIAL_BASE",
        format!("http://127.0.0.1:{fake}/official"),
    );
    let no_admin = http_no_admin();

    // 官方主模型 JSON：带官方 token 经本机网关转发到官方上游（自动补 account id）
    let resp = no_admin
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("official-access-token")
        .json(&json!({"model": "gpt-6.3-astra", "input": "main"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["official"], true, "{body}");
    assert_eq!(body["auth"], "Bearer official-access-token", "{body}");
    assert_eq!(body["account"], "acct-123", "{body}");
    assert_eq!(body["model"], "gpt-6.3-astra", "{body}");

    // 官方 SSE 直接透传
    let resp = no_admin
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("official-access-token")
        .json(&json!({"model": "gpt-6.3-astra", "input": "main", "stream": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert!(resp.headers()["content-type"].to_str().unwrap().contains("text/event-stream"));
    let sse = resp.text().await.unwrap();
    assert!(sse.contains("\"official\":true") && sse.contains("gpt-6.3-astra"), "{sse}");

    // Codex sequential_cutoff 下官方上游只发 delta 时，转发层改写为逐段 done 以便流式显示思考
    let resp = no_admin
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("official-access-token")
        .json(&json!({
            "model": "gpt-6.3-astra",
            "input": "main",
            "stream": true,
            "stream_options": {"reasoning_summary_delivery": "sequential_cutoff"}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let sse = resp.text().await.unwrap();
    assert!(sse.contains("event: response.reasoning_summary_text.done"), "{sse}");
    assert!(sse.contains("\"text\":\"offi\"") && sse.contains("\"text\":\"cial\""), "{sse}");

    // 池内压缩产生的 Tierbend compaction 条目在官方转发前还原为摘要消息：
    // 否则官方后端会把 cmp_ 当自己的密文校验并报 could not be verified。
    let resp = no_admin
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("official-access-token")
        .json(&json!({
            "model": "gpt-6.3-astra",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "earlier"}]},
                {"type": "compaction", "id": "cmp_pool_rewritten", "encrypted_content": "tierbend-compaction:v1
pool summary"},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "continue"}]}
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{:?}", resp.text().await);
    // 官方自己签发的 compaction 密文保持原样可发送
    let resp = no_admin
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("official-access-token")
        .json(&json!({
            "model": "gpt-6.3-astra",
            "input": [
                {"type": "compaction", "id": "cmp_official_keep", "encrypted_content": "gAAAA-official-opaque"},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "continue"}]}
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    // 官方模型列表转发到官方 /models
    let resp = no_admin
        .get(url(&proxy, "/v1/models"))
        .bearer_auth("official-access-token")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let text = resp.text().await.unwrap();
    assert!(text.contains("gpt-6.3-astra"), "{text}");

    // 同一个官方 token 请求池内别名：进入池子调度
    let resp = no_admin
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("official-access-token")
        .json(&json!({"model": "m-pool", "input": "subagent"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-tierbend-account"], "Go-1");
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["model"], "upstream-ok");

    // 本地客户端 Key 不能借道官方模型；错误 token 被拒
    let resp = post_json(&proxy, "/v1/responses", json!({"model": "gpt-6.3-astra", "input": "x"})).await;
    assert_eq!(resp.status(), 404);
    let resp = no_admin
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("wrong-token")
        .json(&json!({"model": "gpt-6.3-astra", "input": "x"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);

    // 官方请求保留到请求日志（codex-official，不进入池内账号/额度统计）；池内请求正常记录
    let logs: Value = http()
        .get(url(&proxy, "/api/requests?limit=50"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rows = logs["requests"].as_array().unwrap();
    let official: Vec<&Value> = rows
        .iter()
        .filter(|r| r["provider"] == "codex-official")
        .collect();
    assert_eq!(official.len(), 5, "{logs}");
    for row in &official {
        assert_eq!(row["route"], "gpt-6.3-astra", "{row}");
        assert_eq!(row["account"], "", "{row}");
        assert_eq!(row["path"], "official", "{row}");
        assert_eq!(row["status"], 200, "{row}");
        assert_eq!(row["weighted_units"].as_f64(), Some(0.0), "{row}");
        assert_eq!(row["cost"].as_f64(), Some(0.0), "{row}");
        assert_eq!(row["decision"], "official;network=direct", "{row}");
    }
    let pool: Vec<&Value> = rows.iter().filter(|r| r["route"] == "m-pool").collect();
    assert_eq!(pool.len(), 1, "{logs}");
    assert_eq!(pool[0]["account"], "Go-1", "{logs}");
    assert!(pool[0]["weighted_units"].as_f64().unwrap_or(0.0) > 0.0, "{logs}");

    std::env::remove_var("TIERBEND_CODEX_OFFICIAL_BASE");
}

#[tokio::test]
async fn aggregation_account_selection_filters_scheduling() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:{fake}/go/v1
    auth: bearer
    accounts:
      - name: Go-1
        api_key: good-key-1
        max_concurrency: 2
      - name: Go-2
        api_key: good-key-2
        max_concurrency: 2
"#
    );
    let mut cfg = base_cfg(
        &providers,
        r#"  m-resp:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
"#,
        "",
        "m-resp",
    );
    cfg.push_str(
        r#"aggregations:
  only2:
    name: 仅账号2
    providers: [go]
    accounts:
      go: [Go-2]
"#,
    );
    let proxy = spawn_proxy(&cfg).await;
    let admin = http();

    let listed: Value = admin
        .get(url(&proxy, "/api/aggregations"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let only2 = listed["aggregations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "only2")
        .unwrap();
    assert_eq!(only2["accounts"]["go"], serde_json::json!(["Go-2"]));
    assert_eq!(only2["account_count"], 1);
    let go = listed["providers"].as_array().unwrap().iter().find(|p| p["name"] == "go").unwrap();
    assert_eq!(go["accounts"], serde_json::json!(["Go-1", "Go-2"]));

    for i in 0..3 {
        let resp = admin
            .post(url(&proxy, "/agg/only2/v1/responses"))
            .bearer_auth("test-key")
            .json(&json!({
                "model": "m-resp",
                "input": "hi",
                "metadata": {"agent": format!("session-{i}")}
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        assert_eq!(resp.headers()["x-tierbend-account"], "Go-2");
    }

    // 聚合作用域外的账号不能用请求头强制覆盖
    let resp = admin
        .post(url(&proxy, "/agg/only2/v1/responses"))
        .bearer_auth("test-key")
        .header("x-pool-account", "Go-1")
        .json(&json!({"model": "m-resp", "input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "override_not_in_aggregation", "{body}");
    assert!(body["error"]["message"].as_str().unwrap().contains("Go-1"), "{body}");

    // 默认聚合仍可使用 Go-1
    let resp = admin
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("x-pool-account", "Go-1")
        .json(&json!({"model": "m-resp", "input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-tierbend-account"], "Go-1");

    // 不存在的账号会被保存接口拒绝
    let resp = admin
        .post(url(&proxy, "/api/aggregations"))
        .json(&json!({"name": "bad", "providers": ["go"], "accounts": {"go": ["Go-9"]}}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
}

