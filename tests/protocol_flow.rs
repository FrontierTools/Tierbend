mod common;
use common::*;

#[tokio::test]
async fn models_and_responses_passthrough() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    let client = http();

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
    assert!(ids.contains(&"m-resp") && ids.contains(&"m-chat"));

    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("user-agent", "codex_cli_rs/0.55.0")
        .json(&json!({"model":"m-resp","input":"hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-tierbend-account"], "Go-1");
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["output"][0]["content"][0]["text"], "hello");

    let reqs: Value = client
        .get(url(&proxy, "/api/requests?limit=5"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let first = &reqs["requests"][0];
    assert_eq!(first["route"], "m-resp");
    assert_eq!(first["account"], "Go-1");
    assert_eq!(first["input_tokens"], 1000);
    assert_eq!(first["new_input_tokens"], 800);
    assert_eq!(first["app"], "Codex");
    let cost = first["cost"].as_f64().unwrap();
    assert!((cost - 0.00232).abs() < 1e-9, "cost={cost}");
    assert!((first["weighted_units"].as_f64().unwrap() - 0.00232).abs() < 1e-9);

    // 成本/用量统计筛选（provider/model/app）
    let filtered: Value = client
        .get(url(&proxy, "/api/usage?range=today&provider=go&model=m-resp&app=Codex"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(filtered["summary"]["requests"], 1);
    assert_eq!(filtered["summary"]["new_input_tokens"], 800);
    assert!((filtered["summary"]["cost"].as_f64().unwrap() - 0.00232).abs() < 1e-9);
    assert_eq!(filtered["currency"], "USD");
    assert!(filtered["filters"]["apps"].as_array().unwrap().iter().any(|v| v == "Codex"));
    let miss: Value = client
        .get(url(&proxy, "/api/usage?range=today&provider=ds"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(miss["summary"]["requests"], 0);

    // 请求日志筛选与速度/首字字段
    let logs: Value = client
        .get(url(&proxy, "/api/requests?range=today&provider=go&ok=true"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(logs["requests"].as_array().unwrap().len(), 1);
    let nofail: Value = client
        .get(url(&proxy, "/api/requests?range=today&ok=false"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(nofail["requests"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn chat_translation_nonstream_and_stream() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;

    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-chat","input":"hi"})).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-tierbend-account"], "DS-1");
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["output"][0]["content"][0]["text"], "hello-chat");

    let resp = post_json(
        &proxy,
        "/v1/messages",
        json!({"model":"m-chat","max_tokens":64,"messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["type"], "message");
    assert_eq!(body["content"][0]["text"], "hello-chat");
    assert_eq!(body["stop_reason"], "end_turn");

    let resp = post_json(
        &proxy,
        "/v1/messages",
        json!({"model":"m-resp","max_tokens":64,"stream":true,"messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(resp.status(), 200);
    let text = resp.text().await.unwrap();
    assert!(text.contains("event: message_start"), "{text}");
    assert!(text.contains("event: content_block_delta"), "{text}");
    assert!(text.contains("hello"), "{text}");
    assert!(text.contains("event: message_stop"), "{text}");

    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-chat","input":"hi","stream":true})).await;
    assert_eq!(resp.status(), 200);
    let text = resp.text().await.unwrap();
    assert!(text.contains("event: response.created"), "{text}");
    assert!(text.contains("response.output_text.delta"), "{text}");
    assert!(text.contains("response.completed"), "{text}");
}

#[tokio::test]
async fn inbound_chat_endpoint_nonstream_and_stream() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;

    // Chat 入站 -> Chat 上游
    let resp = post_json(
        &proxy,
        "/v1/chat/completions",
        json!({"model":"m-chat","messages":[{"role":"system","content":"be brief"},{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["object"], "chat.completion");
    assert_eq!(body["choices"][0]["message"]["content"], "hello-chat");
    assert_eq!(body["choices"][0]["finish_reason"], "stop");

    // Chat 入站 -> Responses 上游（非流式）
    let resp = post_json(
        &proxy,
        "/v1/chat/completions",
        json!({"model":"m-resp","max_tokens":32,"messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["choices"][0]["message"]["content"], "hello");

    // Chat 入站流式 -> Responses 上游
    let resp = post_json(
        &proxy,
        "/v1/chat/completions",
        json!({"model":"m-resp","stream":true,"messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(resp.status(), 200);
    let text = resp.text().await.unwrap();
    assert!(text.contains("\"object\":\"chat.completion.chunk\""), "{text}");
    assert!(text.contains("\"content\":\"hello\""), "{text}");
    assert!(text.contains("\"finish_reason\":\"stop\""), "{text}");
    assert!(text.contains("[DONE]"), "{text}");

    // 未知模型 -> 404 model_not_found
    let resp = post_json(
        &proxy,
        "/v1/chat/completions",
        json!({"model":"nope","messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(resp.status(), 404);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "model_not_found");

    // 未授权 -> 401
    let resp = http()
        .post(url(&proxy, "/v1/chat/completions"))
        .json(&json!({"model":"m-chat","messages":[{"role":"user","content":"hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
}

#[tokio::test]
async fn p1_default_model_translation_failover_overrides_and_decision() {
    let fake = start_fake().await;
    let providers = providers_go_ds(fake);
    // ds（chat）优先、go（responses）次选：web_search 工具无法翻译到 Chat，应故障转移到 go 直通
    let routes = r#"  m-fail:
    - {provider: ds, upstream_model: upstream-chat, priority: 1}
    - {provider: go, upstream_model: upstream-ok, priority: 2}
  m-ov:
    - {provider: ds, upstream_model: upstream-chat, priority: 1}
    - {provider: go, upstream_model: upstream-ok, priority: 2}
"#;
    let cfg = base_cfg(&providers, routes, "", "m-fail");
    let proxy = spawn_proxy(&cfg).await;

    // 缺省模型回落到 default_model（m-fail）
    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .json(&json!({"input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "default model fallback failed");
    assert_eq!(resp.headers()["x-tierbend-account"], "DS-1");

    // 翻译失败故障转移：第一候选 ds 翻译报错，第二候选 go 成功
    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .json(&json!({"model": "m-fail", "input": "hi", "tools": [{"type": "web_search"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "translation failure should fail over");
    assert_eq!(resp.headers()["x-tierbend-account"], "Go-1");
    let reason = resp.headers()["x-tierbend-reason"].to_str().unwrap().to_string();
    assert!(reason.contains("account=Go-1") && reason.contains("strategy="), "reason={reason}");
    let logs: Value = http().get(url(&proxy, "/api/requests?limit=1")).send().await.unwrap().json().await.unwrap();
    let row = &logs["requests"][0];
    let attempts = row["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2, "{row}");
    assert_eq!(attempts[0]["status"], 400, "{row}");
    assert!(attempts[0]["error"].as_str().unwrap().contains("web_search"), "{row}");
    assert_eq!(attempts[1]["account"], "Go-1");
    assert_eq!(attempts[1]["status"], 200);
    assert!(row["decision"].as_str().unwrap().contains("account=Go-1"), "{row}");

    // 请求级覆盖：强制 go（priority 2）忽略路由优先级；非法覆盖返回 400
    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("x-pool-account", "Go-1")
        .json(&json!({"model": "m-fail", "input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-tierbend-account"], "Go-1");
    assert!(resp.headers()["x-tierbend-reason"].to_str().unwrap().starts_with("override=account:Go-1;"));

    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("x-pool-provider", "ds")
        .json(&json!({"model": "m-fail", "input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-tierbend-account"], "DS-1");
    assert!(resp.headers()["x-tierbend-reason"].to_str().unwrap().starts_with("override=provider:ds;"));

    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("x-pool-account", "Nope")
        .json(&json!({"model": "m-fail", "input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("x-pool-provider", "nope")
        .json(&json!({"model": "m-fail", "input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
}

#[tokio::test]
async fn claude_gateway_model_discovery_returns_anthropic_shape() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;

    let openai: Value = http()
        .get(url(&proxy, "/v1/models"))
        .bearer_auth("test-key")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(openai["object"], "list");
    let openai_ids: Vec<&str> = openai["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert!(!openai_ids.is_empty());

    let anth: Value = http()
        .get(url(&proxy, "/v1/models?limit=1000"))
        .bearer_auth("test-key")
        .header("anthropic-version", "2023-06-01")
        .header("user-agent", "claude-code/2.1.352")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(anth.get("object").is_none(), "{anth}");
    assert_eq!(anth["has_more"], false);
    let data = anth["data"].as_array().unwrap();
    let anth_ids: Vec<&str> = data.iter().map(|m| m["id"].as_str().unwrap()).collect();
    assert_eq!(anth_ids, openai_ids);
    for m in data {
        assert_eq!(m["type"], "model");
        assert!(m["display_name"].as_str().is_some(), "{m}");
        assert!(m["description"].as_str().is_some(), "{m}");
    }
    assert_eq!(anth["first_id"], data[0]["id"]);
    assert_eq!(anth["last_id"], data[data.len() - 1]["id"]);

    // Codex 的模型目录查询带 client_version，保持 OpenAI 形状
    let codex: Value = http()
        .get(url(&proxy, "/v1/models?limit=1000&client_version=0.177.0"))
        .bearer_auth("test-key")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(codex["object"], "list");
}

#[tokio::test]
async fn claude_count_tokens_estimates_structure_not_raw_json() {
    async fn count(proxy: &Running, payload: Value) -> u64 {
        let resp = http()
            .post(url(proxy, "/v1/messages/count_tokens"))
            .bearer_auth("test-key")
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: Value = resp.json().await.unwrap();
        body["input_tokens"].as_u64().unwrap()
    }
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    let ascii = count(
        &proxy,
        json!({
            "model": "m-resp",
            "messages": [{"role": "user", "content": "hello"}]
        }),
    )
    .await;
    let cjk = count(
        &proxy,
        json!({
            "model": "m-resp",
            "messages": [{"role": "user", "content": "你好世界"}]
        }),
    )
    .await;
    assert!(cjk > ascii, "ascii={ascii} cjk={cjk}");

    let small_image = count(
        &proxy,
        json!({
            "model": "m-resp",
            "messages": [{"role": "user", "content": [
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "QUJD"}}
            ]}]
        }),
    )
    .await;
    let huge_data = "A".repeat(200_000);
    let huge_image = count(
        &proxy,
        json!({
            "model": "m-resp",
            "messages": [{"role": "user", "content": [
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": huge_data}}
            ]}]
        }),
    )
    .await;
    assert!(small_image > 1_000, "small={small_image}");
    assert!(
        huge_image <= small_image + 4,
        "base64 length must not inflate token estimate: small={small_image} huge={huge_image}"
    );
}

#[tokio::test]
async fn claude_tool_result_images_forward_as_followup_user_media() {
    let _serial = captured_chat_test_lock().lock().await;
    CAPTURED_CHAT.lock().unwrap().clear();
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: cap
    wire: chat
    base_url: http://127.0.0.1:{fake}/cap/v1
    auth: bearer
    accounts:
      - name: Cap-1
        api_key: good-key-cap
        max_concurrency: 2
"#
    );
    let routes = "  m-cap:\n    - {provider: cap, upstream_model: cap-up, priority: 1}\n";
    let cfg = base_cfg(&providers, routes, "", "m-cap");
    let proxy = spawn_proxy(&cfg).await;
    let resp = post_json(
        &proxy,
        "/v1/messages?beta=true",
        json!({
            "model": "tb-claude-m-cap[1m]",
            "max_tokens": 64,
            "stream": false,
            "messages": [
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "call_img", "name": "Read", "input": {"path": "a.png"}}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "call_img", "content": [
                        {"type": "text", "text": "caption"},
                        {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "QUJD"}}
                    ]},
                    {"type": "text", "text": "continue"}
                ]}
            ]
        }),
    )
    .await;
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let captured = CAPTURED_CHAT.lock().unwrap().clone();
    let sent = captured.last().expect("chat request captured");
    let messages = sent["messages"].as_array().unwrap();
    let tool = messages
        .iter()
        .find(|m| m["role"] == "tool" && m["tool_call_id"] == "call_img")
        .unwrap();
    let tool_content = tool["content"].as_str().unwrap();
    assert!(tool_content.contains("caption"), "{tool_content}");
    assert!(tool_content.contains("tool result media moved"), "{tool_content}");
    assert!(!tool_content.contains("QUJD"), "{tool_content}");
    let media = messages
        .iter()
        .find(|m| {
            m["role"] == "user"
                && m["content"]
                    .as_array()
                    .is_some_and(|parts| parts.iter().any(|p| p["type"] == "image_url"))
        })
        .expect("tool result image must be forwarded in a user message");
    let image = media["content"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["type"] == "image_url")
        .unwrap();
    assert_eq!(image["image_url"]["url"], "data:image/png;base64,QUJD");
}


#[tokio::test]
async fn pool_responses_strips_stream_options_and_previous_response_id() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;

    // 模拟 Codex 携带 stream_options / previous_response_id 的完整对话请求；
    // 假上游遇到这两个字段会返回 405，与 OpenCode Go portable routing 报错一致。
    let resp = post_json(
        &proxy,
        "/v1/responses",
        json!({
            "model": "m-resp",
            "input": [{"role": "user", "content": [{"type": "input_text", "text": "hi"}]}],
            "stream": false,
            "stream_options": {"include_usage": true},
            "previous_response_id": "resp_prev"
        }),
    )
    .await;
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["output"][0]["content"][0]["text"], "hello");

    let resp = post_json(
        &proxy,
        "/v1/responses",
        json!({
            "model": "m-resp",
            "input": "hi",
            "stream": true,
            "stream_options": {"include_usage": true},
            "previous_response_id": "resp_prev"
        }),
    )
    .await;
    assert_eq!(resp.status(), 200);
    assert!(resp.headers()["content-type"].to_str().unwrap().contains("text/event-stream"));
    let sse = resp.text().await.unwrap();
    assert!(sse.contains("response.completed"), "{sse}");
}

#[tokio::test]
async fn claude_request_to_chat_upstream_maps_reasoning_stop_and_tool_choice() {
    let _serial = captured_chat_test_lock().lock().await;
    CAPTURED_CHAT.lock().unwrap().clear();
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: cap
    wire: chat
    base_url: http://127.0.0.1:{fake}/cap/v1
    auth: bearer
    accounts:
      - name: Cap-1
        api_key: good-key-cap
        max_concurrency: 2
"#
    );
    let routes = "  m-cap:\n    - {provider: cap, upstream_model: cap-up, priority: 1}\n";
    let cfg = base_cfg(&providers, routes, "", "m-cap");
    let proxy = spawn_proxy(&cfg).await;
    let resp = post_json(
        &proxy,
        "/v1/messages?beta=true",
        json!({
            "model": "tb-claude-m-cap[1m]",
            "max_tokens": 64,
            "stream": false,
            "messages": [{"role": "user", "content": "hi"}],
            "thinking": {"type": "adaptive", "display": "omitted"},
            "output_config": {"effort": "high"},
            "stop_sequences": ["END"],
            "tools": [{"name": "Bash", "input_schema": {"type": "object"}}],
            "tool_choice": {"type": "none"}
        }),
    )
    .await;
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let captured = CAPTURED_CHAT.lock().unwrap().clone();
    let sent = captured.last().expect("chat request captured");
    assert_eq!(sent["reasoning_effort"], "high", "{sent}");
    assert_eq!(sent["stop"], json!(["END"]), "{sent}");
    assert_eq!(sent["tool_choice"], "none", "{sent}");
}

#[tokio::test]
async fn provider_reasoning_levels_map_to_upstream_native_effort() {
    let _serial = captured_chat_test_lock().lock().await;
    CAPTURED_CHAT.lock().unwrap().clear();
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: cap
    wire: chat
    base_url: http://127.0.0.1:{fake}/cap/v1
    auth: bearer
    supports_reasoning_effort: true
    reasoning_effort_levels: [low, high, max]
    accounts:
      - name: Cap-1
        api_key: good-key-cap
        max_concurrency: 2
"#
    );
    let routes = "  m-cap:
    - {provider: cap, upstream_model: cap-up, priority: 1}
";
    let cfg = base_cfg(&providers, routes, "", "m-cap");
    let proxy = spawn_proxy(&cfg).await;

    // Claude 路由：xhigh 经供应商原生档位钳制到 max，low 保持 low
    let resp = post_json(
        &proxy,
        "/v1/messages",
        json!({
            "model": "tb-claude-m-cap[1m]",
            "max_tokens": 64,
            "stream": false,
            "messages": [{"role": "user", "content": "hi"}],
            "thinking": {"type": "adaptive"},
            "output_config": {"effort": "xhigh"}
        }),
    )
    .await;
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    {
        let captured = CAPTURED_CHAT.lock().unwrap().clone();
        let sent = captured.last().expect("chat request captured");
        assert_eq!(sent["reasoning_effort"], "max", "{sent}");
    }

    // Responses 入站：medium 上钳到 high，ultra 钳到 max
    let resp = post_json(
        &proxy,
        "/v1/responses",
        json!({
            "model": "m-cap",
            "input": "hi",
            "reasoning": {"effort": "medium"}
        }),
    )
    .await;
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    {
        let captured = CAPTURED_CHAT.lock().unwrap().clone();
        let sent = captured.last().expect("chat request captured");
        assert_eq!(sent["reasoning_effort"], "high", "{sent}");
    }

    // 不支持思考强度时不发送 reasoning_effort
    let providers_off = format!(
        r#"  - name: cap
    wire: chat
    base_url: http://127.0.0.1:{fake}/cap/v1
    auth: bearer
    supports_reasoning_effort: false
    reasoning_effort_levels: [low, high, max]
    accounts:
      - name: Cap-1
        api_key: good-key-cap
        max_concurrency: 2
"#
    );
    let cfg_off = base_cfg(&providers_off, routes, "", "m-cap");
    let proxy_off = spawn_proxy(&cfg_off).await;
    let resp = post_json(
        &proxy_off,
        "/v1/responses",
        json!({
            "model": "m-cap",
            "input": "hi",
            "reasoning": {"effort": "high"}
        }),
    )
    .await;
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    {
        let captured = CAPTURED_CHAT.lock().unwrap().clone();
        let sent = captured.last().expect("chat request captured");
        assert!(sent.get("reasoning_effort").is_none(), "{sent}");
    }
}

#[tokio::test]
async fn translated_stream_without_terminal_event_returns_error() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: trunc
    wire: responses
    base_url: http://127.0.0.1:{fake}/trunc/v1
    auth: bearer
    accounts:
      - name: T1
        api_key: good-key-1
        max_concurrency: 2
  - name: truncchat
    wire: chat
    base_url: http://127.0.0.1:{fake}/truncchat/v1
    auth: bearer
    accounts:
      - name: T2
        api_key: good-key-2
        max_concurrency: 2
"#
    );
    let routes = "  m-trunc-resp:\n    - {provider: trunc, upstream_model: up-r, priority: 1}\n  m-trunc-chat:\n    - {provider: truncchat, upstream_model: up-c, priority: 1}\n";
    let cfg = base_cfg(&providers, routes, "", "m-trunc-resp");
    let proxy = spawn_proxy(&cfg).await;

    // Anthropic 翻译链路：上游没有终态事件时必须给客户端 error 事件，不能补成 end_turn。
    for model in ["m-trunc-resp", "m-trunc-chat"] {
        let resp = post_json(
            &proxy,
            "/v1/messages?beta=true",
            json!({
                "model": model,
                "max_tokens": 64,
                "stream": true,
                "messages": [{"role": "user", "content": "hi"}]
            }),
        )
        .await;
        assert_eq!(resp.status(), 200);
        let sse = resp.text().await.unwrap();
        assert!(sse.contains("\"type\":\"error\""), "{model}: {sse}");
        assert!(!sse.contains("message_stop"), "{model}: {sse}");
        assert!(!sse.contains("end_turn"), "{model}: {sse}");
    }

    // 原生 Responses 池内透传：缺终态时也追加 error 事件并记为错误日志。
    let resp = post_json(
        &proxy,
        "/v1/responses",
        json!({"model": "m-trunc-resp", "stream": true, "input": "hi"}),
    )
    .await;
    assert_eq!(resp.status(), 200);
    let sse = resp.text().await.unwrap();
    assert!(sse.contains("\"type\":\"error\""), "{sse}");
}

#[tokio::test]
async fn pool_responses_strips_codex_openai_only_fields() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: strict
    wire: responses
    base_url: http://127.0.0.1:{fake}/strict/v1
    auth: bearer
    accounts:
      - name: Strict-1
        api_key: good-key-strict
        max_concurrency: 2
"#
    );
    let routes = "  m-resp:\n    - {provider: strict, upstream_model: m-strict, priority: 1}\n";
    let cfg = base_cfg(&providers, routes, "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    CAPTURED_STRICT.lock().unwrap().clear();

    // 模拟官方登录的 Codex 创建子 Agent：按 ChatGPT 登录附带 access_programs，并按内置
    // openai 分支附带 include / configuration_update / 条目级密文等私有字段。假上游像
    // OpenCode Go 一样严格拒绝这些字段；Tierbend 池内应在出站前剥离，但保留 reasoning
    // 条目的 encrypted_content 与普通对话内容。
    let resp = post_json(
        &proxy,
        "/v1/responses",
        json!({
            "model": "m-resp",
            "stream": false,
            "access_programs": {"cyber": "standard"},
            "include": ["reasoning.encrypted_content", "output.encrypted_content"],
            "stream_options": {"reasoning_summary_delivery": "sequential_cutoff"},
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "hi"}],
                    "internal_chat_message_metadata_passthrough": {"turn_id": "t1"}
                },
                {"type": "configuration_update", "reasoning": {"effort": "high"}},
                {
                    "type": "reasoning",
                    "summary": [],
                    "encrypted_content": "gAAAA-reasoning"
                },
                {
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": "ok"}],
                    "encrypted_content": "gAAAA-message"
                },
                {
                    "type": "function_call",
                    "call_id": "c1",
                    "name": "spawn_agent",
                    "arguments": "{}",
                    "encrypted_content": "gAAAA-call",
                    "encrypted_function_args": ["message"]
                },
                {"type": "function_call_output", "call_id": "c1", "output": "done"}
            ]
        }),
    )
    .await;
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["output"][0]["content"][0]["text"], "strict-ok");

    let captured = CAPTURED_STRICT.lock().unwrap().clone();
    let sent = captured.last().expect("upstream request captured");
    assert!(sent.get("access_programs").is_none(), "{sent}");
    assert!(sent.get("stream_options").is_none(), "{sent}");
    assert_eq!(sent["include"], json!(["reasoning.encrypted_content"]), "{sent}");
    assert_eq!(
        sent["input"],
        json!([
            {
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "hi"}]
            },
            {
                "type": "reasoning",
                "summary": [],
                "encrypted_content": "gAAAA-reasoning"
            },
            {
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "ok"}]
            },
            {
                "type": "function_call",
                "call_id": "c1",
                "name": "spawn_agent",
                "arguments": "{}"
            },
            {"type": "function_call_output", "call_id": "c1", "output": "done"}
        ])
    );
}

#[tokio::test]
async fn pool_ws_responses_strips_codex_openai_only_fields() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    let mut request = format!("ws://{}/v1/responses", proxy.addr)
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", "Bearer test-key".parse().unwrap());
    let (mut ws, upgrade) = connect_async(request).await.unwrap();
    assert_eq!(upgrade.status(), StatusCode::SWITCHING_PROTOCOLS);
    send_ws_json(
        &mut ws,
        &json!({
            "type": "response.create",
            "model": "m-resp",
            "stream": true,
            "access_programs": {"cyber": "standard"},
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "hi"}],
                    "internal_chat_message_metadata_passthrough": {"turn_id": "t1"}
                },
                {"type": "configuration_update", "reasoning": {"effort": "high"}}
            ],
            "tools": [],
            "tool_choice": "auto",
            "parallel_tool_calls": true,
            "store": false
        }),
    )
    .await;
    let events = collect_ws_events(&mut ws).await;
    assert!(
        events.iter().any(|e| e["type"] == "response.completed"),
        "events={events:?}"
    );
    let _ = ws.close(None).await;
}

#[tokio::test]
async fn pool_sequential_reasoning_summary_streams_as_done_chunks() {
    let fake = start_fake().await;
    let cfg = base_cfg(
        &providers_go_ds(fake),
        "  m-reasoning:
    - {provider: go, upstream_model: m-reasoning, priority: 1}
",
        "",
        "m-reasoning",
    );
    let proxy = spawn_proxy(&cfg).await;
    let resp = post_json(
        &proxy,
        "/v1/responses",
        json!({
            "model": "m-reasoning",
            "input": "hi",
            "stream": true,
            "stream_options": {"reasoning_summary_delivery": "sequential_cutoff"},
            "reasoning": {"effort": "high", "summary": "detailed"}
        }),
    )
    .await;
    assert_eq!(resp.status(), 200);
    let sse = resp.text().await.unwrap();
    let events: Vec<Value> = sse
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
        .collect();
    let done: Vec<_> = events
        .iter()
        .filter(|e| e["type"] == "response.reasoning_summary_text.done")
        .collect();
    assert_eq!(done.len(), 2, "{sse}");
    assert_eq!(done[0]["text"], "Thi");
    assert_eq!(done[1]["text"], "nk");
    assert!(events.iter().any(|e| e["type"] == "response.output_text.delta" && e["delta"] == "hello"));
    assert!(events.iter().any(|e| e["type"] == "response.completed"));
}

#[tokio::test]
async fn pool_remote_compaction_v2_works_on_chat_only_gateway() {
    let fake = start_fake().await;
    CAPTURED_COMPACT.lock().unwrap().clear();
    let providers = format!(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:{fake}/compact/v1
    auth: bearer
    accounts:
      - name: Go-1
        api_key: good-key-1
        max_concurrency: 2
"#
    );
    let cfg = base_cfg(
        &providers,
        "  m-compact:
    - {provider: go, upstream_model: m-compact, priority: 1}
",
        "",
        "m-compact",
    );
    let proxy = spawn_proxy(&cfg).await;

    // 1) Codex 远程压缩 V2 请求：历史 + compaction_trigger，模拟网关不能翻译该控制项
    let resp = post_json(
        &proxy,
        "/v1/responses",
        json!({
            "model": "m-compact",
            "instructions": "You are Codex.",
            "tools": [{"type": "function", "name": "shell", "parameters": {"type": "object"}}],
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "long history"}]},
                {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "old answer"}]},
                {"type": "compaction_trigger"}
            ],
            "stream": true,
            "stream_options": {"reasoning_summary_delivery": "sequential_cutoff"}
        }),
    )
    .await;
    assert_eq!(resp.status(), 200);
    let sse = resp.text().await.unwrap();
    let events: Vec<Value> = sse
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
        .collect();
    let compact_items: Vec<&Value> = events
        .iter()
        .filter(|e| e["type"] == "response.output_item.done" && e["item"]["type"] == "compaction")
        .map(|e| &e["item"])
        .collect();
    assert_eq!(compact_items.len(), 1, "{sse}");
    assert!(
        !events.iter().any(|e| e["type"] == "response.output_item.done"
            && e["item"]["type"] == "message"),
        "{sse}"
    );
    let completed = events
        .iter()
        .find(|e| e["type"] == "response.completed")
        .expect("completed event");
    assert_eq!(completed["response"]["output"].as_array().unwrap().len(), 1, "{sse}");
    assert_eq!(completed["response"]["output"][0]["type"], "compaction", "{sse}");
    let encrypted = compact_items[0]["encrypted_content"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        encrypted.contains("SUMMARY: keep working on compaction fix"),
        "{encrypted}"
    );

    {
        let captures = CAPTURED_COMPACT.lock().unwrap();
        let first = &captures[0];
        let items = first["input"].as_array().unwrap();
        assert!(
            items.iter().all(|it| it["type"] != "compaction_trigger"),
            "{first}"
        );
        assert!(first.get("tools").is_none(), "{first}");
        assert!(
            items
                .last()
                .unwrap()
                .to_string()
                .contains("CONTEXT CHECKPOINT COMPACTION"),
            "{first}"
        );
    }
    let logs: Value = http()
        .get(url(&proxy, "/api/requests?limit=2"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(logs["requests"][0]["compact"], true);
    assert_eq!(logs["requests"][0]["input_tokens"], 1200);

    // 2) 后续普通请求回放 compaction 项：上游不能看到 compaction 项，只能看到摘要文本
    let resp2 = post_json(
        &proxy,
        "/v1/responses",
        json!({
            "model": "m-compact",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "before"}]},
                {"type": "compaction", "encrypted_content": encrypted},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "what next?"}]}
            ],
            "stream": true
        }),
    )
    .await;
    assert_eq!(resp2.status(), 200);
    let sse2 = resp2.text().await.unwrap();
    assert!(sse2.contains("after-compact-reply"), "{sse2}");
    let captures = CAPTURED_COMPACT.lock().unwrap();
    let second = &captures[1];
    let second_text = second.to_string();
    assert!(
        second["input"]
            .as_array()
            .unwrap()
            .iter()
            .all(|it| it["type"] != "compaction"),
        "{second}"
    );
    assert!(
        second_text.contains("SUMMARY: keep working on compaction fix"),
        "{second}"
    );
    assert!(
        second_text.contains("use the information in this summary"),
        "{second}"
    );
}

#[tokio::test]
async fn pool_remote_compaction_v2_works_over_websocket() {
    let fake = start_fake().await;
    CAPTURED_COMPACT_WS.lock().unwrap().clear();
    let providers = format!(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:{fake}/compactws/v1
    auth: bearer
    accounts:
      - name: Go-1
        api_key: good-key-1
        max_concurrency: 2
"#
    );
    let cfg = base_cfg(
        &providers,
        "  m-compact:
    - {provider: go, upstream_model: m-compact, priority: 1}
",
        "",
        "m-compact",
    );
    let proxy = spawn_proxy(&cfg).await;

    let mut request = format!("ws://{}/v1/responses", proxy.addr)
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", "Bearer test-key".parse().unwrap());
    request
        .headers_mut()
        .insert("user-agent", "codex_cli_rs/0.177.4".parse().unwrap());
    let (mut ws, _) = connect_async(request).await.unwrap();

    send_ws_json(
        &mut ws,
        &json!({
            "type": "response.create",
            "model": "m-compact",
            "stream": true,
            "tools": [{"type": "function", "name": "shell", "parameters": {"type": "object"}}],
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "long history"}]},
                {"type": "compaction_trigger"}
            ],
            "store": false,
            "include": []
        }),
    )
    .await;
    let events = collect_ws_events(&mut ws).await;
    let done: Vec<_> = events
        .iter()
        .filter(|e| e["type"] == "response.output_item.done" && e["item"]["type"] == "compaction")
        .collect();
    assert_eq!(done.len(), 1, "{events:?}");
    let encrypted = done[0]["item"]["encrypted_content"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(encrypted.contains("SUMMARY: keep working on compaction fix"));
    let completed = events
        .iter()
        .find(|e| e["type"] == "response.completed")
        .expect("completed missing");
    assert_eq!(completed["response"]["output"][0]["type"], "compaction");
    {
        let caps = CAPTURED_COMPACT_WS.lock().unwrap();
        assert!(!caps[0].to_string().contains("compaction_trigger"), "{}", caps[0]);
        assert!(caps[0].get("tools").is_none(), "{}", caps[0]);
    }

    send_ws_json(
        &mut ws,
        &json!({
            "type": "response.create",
            "model": "m-compact",
            "stream": true,
            "input": [
                {"type": "compaction", "encrypted_content": encrypted},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "continue"}]}
            ],
            "store": false,
            "include": []
        }),
    )
    .await;
    let events2 = collect_ws_events(&mut ws).await;
    let text: String = events2
        .iter()
        .filter(|e| e["type"] == "response.output_text.delta")
        .filter_map(|e| e["delta"].as_str())
        .collect();
    assert_eq!(text, "after-compact-reply", "{events2:?}");
    let caps = CAPTURED_COMPACT_WS.lock().unwrap();
    let replay = caps[1].to_string();
    assert!(!replay.contains("tierbend-compaction:v1"), "{replay}");
    assert!(replay.contains("SUMMARY: keep working on compaction fix"), "{replay}");
}

#[tokio::test]
async fn responses_websocket_warmup_incremental_chain_and_full_input() {
    let _serial = captured_chat_test_lock().lock().await;
    CAPTURED_CHAT.lock().unwrap().clear();
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: cap
    wire: chat
    base_url: http://127.0.0.1:{fake}/cap/v1
    auth: bearer
    accounts:
      - name: Cap-1
        api_key: good-key-cap
        max_concurrency: 2
"#
    );
    let routes = "  m-cap:\n    - {provider: cap, upstream_model: upstream-cap, priority: 1}\n";
    let cfg = base_cfg(&providers, routes, "", "m-cap");
    let proxy = spawn_proxy(&cfg).await;

    // 鉴权失败必须在升级前返回 401。
    let mut bad = format!("ws://{}/v1/responses", proxy.addr)
        .into_client_request()
        .unwrap();
    bad.headers_mut()
        .insert("authorization", "Bearer wrong-key".parse().unwrap());
    assert!(connect_async(bad).await.is_err());

    let mut request = format!("ws://{}/v1/responses", proxy.addr)
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", "Bearer test-key".parse().unwrap());
    request
        .headers_mut()
        .insert("user-agent", "codex_cli_rs/0.177.4".parse().unwrap());
    let (mut ws, upgrade) = connect_async(request).await.unwrap();
    assert_eq!(upgrade.status(), StatusCode::SWITCHING_PROTOCOLS);

    // 1) generate:false 预热帧只回 created/completed，不打上游。
    send_ws_json(
        &mut ws,
        &json!({
            "type": "response.create",
            "model": "m-cap",
            "stream": true,
            "generate": false,
            "input": [
                {"role": "developer", "content": [{"type": "input_text", "text": "warmup-dev"}]},
                {"role": "user", "content": [{"type": "input_text", "text": "older question"}]}
            ],
            "tools": [],
            "tool_choice": "auto",
            "parallel_tool_calls": true,
            "store": false,
            "include": []
        }),
    )
    .await;
    let warm = collect_ws_events(&mut ws).await;
    assert!(warm.iter().any(|e| e["type"] == "response.created"));
    let warm_completed = warm
        .iter()
        .find(|e| e["type"] == "response.completed")
        .expect("warmup completed missing");
    let warm_id = warm_completed["response"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(warm_id.starts_with("resp_ws_warmup_"));
    assert!(
        CAPTURED_CHAT.lock().unwrap().is_empty(),
        "warmup must not call upstream"
    );

    // 2) 第一轮生成：只带增量 input + previous_response_id=预热 id。
    send_ws_json(
        &mut ws,
        &json!({
            "type": "response.create",
            "model": "m-cap",
            "stream": true,
            "previous_response_id": warm_id,
            "input": [{"role": "user", "content": [{"type": "input_text", "text": "hello now"}]}],
            "tools": [],
            "tool_choice": "auto",
            "parallel_tool_calls": true,
            "store": false,
            "include": []
        }),
    )
    .await;
    let first = collect_ws_events(&mut ws).await;
    let text: String = first
        .iter()
        .filter(|e| e["type"] == "response.output_text.delta")
        .filter_map(|e| e["delta"].as_str())
        .collect();
    assert_eq!(text, "hello-chat", "first events: {first:?}");
    let first_completed = first
        .iter()
        .find(|e| e["type"] == "response.completed")
        .expect("first completed missing");
    let first_id = first_completed["response"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    {
        let captured = CAPTURED_CHAT.lock().unwrap().clone();
        assert_eq!(captured.len(), 1);
        let messages = captured[0]["messages"].to_string();
        for needle in ["warmup-dev", "older question", "hello now"] {
            assert!(
                messages.contains(needle),
                "first upstream missing {needle}: {messages}"
            );
        }
    }

    // 3) 第二轮生成：增量只带新用户消息，链里应补回第一轮 user + assistant 输出。
    send_ws_json(
        &mut ws,
        &json!({
            "type": "response.create",
            "model": "m-cap",
            "stream": true,
            "previous_response_id": first_id,
            "input": [{"role": "user", "content": [{"type": "input_text", "text": "second question"}]}],
            "tools": [],
            "tool_choice": "auto",
            "parallel_tool_calls": true,
            "store": false,
            "include": []
        }),
    )
    .await;
    let second = collect_ws_events(&mut ws).await;
    assert!(second.iter().any(|e| e["type"] == "response.completed"));
    {
        let captured = CAPTURED_CHAT.lock().unwrap().clone();
        assert_eq!(captured.len(), 2);
        let messages = captured[1]["messages"].to_string();
        for needle in [
            "warmup-dev",
            "older question",
            "hello now",
            "hello-chat",
            "second question",
        ] {
            assert!(
                messages.contains(needle),
                "second upstream missing {needle}: {messages}"
            );
        }
    }

    // 预热不落请求日志，两轮生成各一条。
    let logs: Value = http()
        .get(url(&proxy, "/api/requests?limit=10"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rows = logs["requests"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "logs={logs}");
    assert!(rows
        .iter()
        .all(|r| r["route"] == "m-cap" && r["app"] == "Codex"));

    let _ = ws.close(None).await;
}

#[tokio::test]
async fn responses_websocket_official_model_forwards_and_logs_official() {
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
    let cfg_yaml = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let path = tmp.path().join("cfg.yaml");
    std::fs::write(&path, &cfg_yaml).unwrap();
    let cfg = config::load(&path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("agents-missing"))
        .with_state_path(tmp.path().join("state/agents.json"));
    let proxy = spawn_proxy_with_agents(&cfg_yaml, runtime).await;
    let _base = OfficialBaseEnvGuard::set(&format!("http://127.0.0.1:{fake}/official"));

    let mut request = format!("ws://{}/v1/responses", proxy.addr)
        .into_client_request()
        .unwrap();
    request.headers_mut().insert(
        "user-agent",
        "codex_cli_rs/0.177.4".parse().unwrap(),
    );
    request
        .headers_mut()
        .insert("authorization", "Bearer official-access-token".parse().unwrap());
    let (mut ws, upgrade) = connect_async(request).await.unwrap();
    assert_eq!(upgrade.status(), StatusCode::SWITCHING_PROTOCOLS);

    send_ws_json(
        &mut ws,
        &json!({
            "type": "response.create",
            "model": "gpt-6.3-astra",
            "stream": true,
            "input": [{"role": "user", "content": [{"type": "input_text", "text": "official over ws"}]}],
            "tools": [],
            "tool_choice": "auto",
            "parallel_tool_calls": true,
            "store": false,
            "include": [],
            "stream_options": {"reasoning_summary_delivery": "sequential_cutoff"}
        }),
    )
    .await;
    let mut events = Vec::new();
    for _ in 0..3 {
        let msg = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next())
            .await
            .expect("timed out waiting for official ws event")
            .unwrap()
            .unwrap();
        let WsMessage::Text(text) = msg else {
            panic!("expected text event");
        };
        events.push(serde_json::from_str::<Value>(text.as_str()).unwrap());
    }
    assert_eq!(events[0]["type"], "response.created");
    assert_eq!(events[0]["official"], true, "event={}", events[0]);
    assert_eq!(events[0]["model"], "gpt-6.3-astra", "event={}", events[0]);
    assert_eq!(events[1]["type"], "response.reasoning_summary_text.done", "events={events:?}");
    assert_eq!(events[1]["text"], "offi", "events={events:?}");
    assert_eq!(events[2]["type"], "response.reasoning_summary_text.done", "events={events:?}");
    assert_eq!(events[2]["text"], "cial", "events={events:?}");

    // 官方请求保留到请求日志（codex-official）；账号/池内额度字段为空或 0。
    let mut official_row = Value::Null;
    for _ in 0..40 {
        let logs: Value = http()
            .get(url(&proxy, "/api/requests?limit=10"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let rows = logs["requests"].as_array().cloned().unwrap_or_default();
        if let Some(row) = rows.iter().find(|r| r["provider"] == "codex-official") {
            official_row = row.clone();
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(official_row["provider"], "codex-official");
    assert_eq!(official_row["route"], "gpt-6.3-astra", "row={official_row}");
    assert_eq!(official_row["account"], "", "row={official_row}");
    assert_eq!(official_row["app"], "Codex", "row={official_row}");
    assert_eq!(official_row["path"], "official", "row={official_row}");
    assert_eq!(official_row["status"], 200, "row={official_row}");
    assert_eq!(official_row["weighted_units"].as_f64(), Some(0.0), "row={official_row}");
    // 用量统计的供应商维度也保留官方请求（codex-official），但池内额度权重为 0。
    let usage: Value = http()
        .get(url(&proxy, "/api/usage?range=today"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let providers = usage["breakdown"]["providers"].as_array().cloned().unwrap_or_default();
    assert!(
        providers.iter().any(|r| r["key"] == "codex-official"),
        "usage={usage}"
    );
    assert_eq!(usage["summary"]["requests"], 1, "usage={usage}");
    assert_eq!(usage["summary"]["weighted_units"].as_f64(), Some(0.0), "usage={usage}");
    let _ = ws.close(None).await;
}

