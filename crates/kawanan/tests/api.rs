//! HTTP API against Postgres (`DATABASE_URL`); ignored otherwise. One sequential flow because the
//! first-admin rule needs an empty `users` table.
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use base64::Engine;
use http_body_util::BodyExt;
use kawanan::server::{self, AppState, ServerConfig};
use kawanan_app::config::Settings;
use kawanan_app::db;
use kawanan_app::exec::crypto::SecretBox;
use serde_json::{Value, json};
use tower::ServiceExt;

struct Resp {
    status: StatusCode,
    cookie: Option<String>,
    body: Value,
}

async fn call(
    app: &Router,
    method: Method,
    uri: &str,
    auth: Option<(&str, &str)>,
    body: Option<Value>,
) -> Resp {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some((k, v)) = auth {
        req = req.header(k, v);
    }
    let req = match body {
        Some(b) => req
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(b.to_string())),
        None => req.body(Body::empty()),
    }
    .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let cookie = resp
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .map(|c| c.split(';').next().unwrap().to_string());
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    Resp {
        status,
        cookie,
        body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    }
}

fn cookie(c: &str) -> Option<(&str, &str)> {
    Some(("cookie", c))
}

#[tokio::test]
async fn openapi_lists_hunts_without_a_database() {
    let doc = serde_json::to_value(server::openapi()).unwrap();
    assert!(doc["paths"]["/api/v1/hunts"].is_object());
    assert!(doc["paths"]["/api/v1/brokers/{id}/execute"].is_object());
}

#[tokio::test]
#[ignore = "needs DATABASE_URL"]
async fn api_flow() {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
    let pool = db::connect(&url).await.unwrap();
    db::migrate(&pool).await.unwrap();
    sqlx::query("TRUNCATE users CASCADE")
        .execute(&pool)
        .await
        .unwrap();
    let key = base64::engine::general_purpose::STANDARD.encode([7u8; 32]);
    let cfg = ServerConfig {
        allow_signup: false,
        cookie_secure: false,
        allow_env_keys: false,
        data_dir: std::env::temp_dir().join("kwn-api-test"),
        web_dir: "web/dist".into(),
    };
    let app = server::router(AppState::new(
        pool.clone(),
        SecretBox::from_base64(&key).unwrap(),
        Settings::default(),
        cfg,
    ));

    let h = call(&app, Method::GET, "/api/v1/health", None, None).await;
    assert_eq!(
        (h.status, h.body["status"].as_str()),
        (StatusCode::OK, Some("ok"))
    );
    let spec = call(&app, Method::GET, "/api/openapi.json", None, None).await;
    assert!(spec.body["paths"]["/api/v1/hunts"].is_object());
    assert_eq!(
        call(&app, Method::GET, "/api/v1/auth/me", None, None)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );

    // first user becomes admin, the second is refused
    let reg = call(
        &app,
        Method::POST,
        "/api/v1/auth/register",
        None,
        Some(json!({"email": "A@Example.com", "password": "correct horse battery"})),
    )
    .await;
    assert_eq!(reg.status, StatusCode::CREATED);
    assert_eq!(reg.body["role"], "admin");
    assert_eq!(reg.body["email"], "a@example.com");
    let second = call(
        &app,
        Method::POST,
        "/api/v1/auth/register",
        None,
        Some(json!({"email": "b@example.com", "password": "correct horse battery"})),
    )
    .await;
    assert_eq!(second.status, StatusCode::FORBIDDEN);

    // login cookie -> /auth/me; wrong password -> 401
    let bad = call(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        None,
        Some(json!({"email": "a@example.com", "password": "nope nope nope"})),
    )
    .await;
    assert_eq!(bad.status, StatusCode::UNAUTHORIZED);
    let login = call(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        None,
        Some(json!({"email": "a@example.com", "password": "correct horse battery"})),
    )
    .await;
    assert_eq!(login.status, StatusCode::OK);
    let a = login.cookie.expect("session cookie");
    let me = call(&app, Method::GET, "/api/v1/auth/me", cookie(&a), None).await;
    assert_eq!(me.body["email"], "a@example.com");

    // API token as bearer
    let tok = call(
        &app,
        Method::POST,
        "/api/v1/tokens",
        cookie(&a),
        Some(json!({"name": "ci"})),
    )
    .await;
    assert_eq!(tok.status, StatusCode::CREATED);
    let plain = tok.body["token"].as_str().unwrap().to_string();
    assert!(plain.starts_with("kwn_"));
    let bearer = format!("Bearer {plain}");
    assert_eq!(
        call(
            &app,
            Method::GET,
            "/api/v1/auth/me",
            Some(("authorization", &bearer)),
            None
        )
        .await
        .status,
        StatusCode::OK
    );
    assert!(
        call(&app, Method::GET, "/api/v1/tokens", cookie(&a), None)
            .await
            .body[0]["token"]
            .is_null()
    );

    // user B cannot see A's hunt
    let hunt = call(
        &app,
        Method::POST,
        "/api/v1/hunts",
        cookie(&a),
        Some(json!({"name": "h1", "config": {}})),
    )
    .await;
    assert_eq!(hunt.status, StatusCode::CREATED, "{}", hunt.body);
    let hid = hunt.body["id"].as_str().unwrap().to_string();
    let invalid = call(
        &app,
        Method::POST,
        "/api/v1/hunts",
        cookie(&a),
        Some(json!({"name": "h2", "config": {"backtest": {"oos_fraction": 2.0}}})),
    )
    .await;
    assert_eq!(invalid.status, StatusCode::BAD_REQUEST);
    let b_user = db::users::create(
        &pool,
        "b@example.com",
        &db::auth::hash_password("another long password"),
        None,
        "user",
    )
    .await
    .unwrap();
    let b = format!(
        "kwn_session={}",
        db::auth::create_session(&pool, b_user.id).await.unwrap()
    );
    assert_eq!(
        call(
            &app,
            Method::GET,
            &format!("/api/v1/hunts/{hid}"),
            cookie(&b),
            None
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(&app, Method::GET, "/api/v1/hunts", cookie(&b), None)
            .await
            .body,
        json!([])
    );
    assert_eq!(
        call(
            &app,
            Method::GET,
            &format!("/api/v1/hunts/{hid}"),
            cookie(&a),
            None
        )
        .await
        .status,
        StatusCode::OK
    );
    assert_eq!(
        call(&app, Method::GET, "/api/v1/admin/users", cookie(&b), None)
            .await
            .status,
        StatusCode::FORBIDDEN
    );

    // mutation without a JSON content type
    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/v1/hunts/{hid}/run"))
        .header(header::COOKIE, &a)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(req).await.unwrap().status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );

    // live submit needs the live switch
    let acct = call(&app, Method::POST, "/api/v1/brokers", cookie(&a), Some(json!({"venue": "binance", "environment": "live", "label": "main", "credentials": {"api_key": "k", "api_secret": "s"}}))).await;
    assert_eq!(acct.status, StatusCode::CREATED, "{}", acct.body);
    let bid = acct.body["id"].as_str().unwrap().to_string();
    let exec = call(
        &app,
        Method::POST,
        &format!("/api/v1/brokers/{bid}/execute"),
        cookie(&a),
        Some(json!({"portfolio_id": "x", "submit": true})),
    )
    .await;
    assert_eq!(exec.status, StatusCode::FORBIDDEN);
    assert_eq!(
        exec.body["error"],
        "live trading is not enabled for this account"
    );
    let wrong = call(
        &app,
        Method::POST,
        &format!("/api/v1/brokers/{bid}/enable-live"),
        cookie(&a),
        Some(json!({"password": "wrong"})),
    )
    .await;
    assert_eq!(wrong.status, StatusCode::FORBIDDEN);
    let ok = call(
        &app,
        Method::POST,
        &format!("/api/v1/brokers/{bid}/enable-live"),
        cookie(&a),
        Some(json!({"password": "correct horse battery"})),
    )
    .await;
    assert_eq!(ok.body["live_enabled"], true);
    // B cannot touch A's account
    assert_eq!(
        call(
            &app,
            Method::DELETE,
            &format!("/api/v1/brokers/{bid}"),
            cookie(&b),
            None
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );

    // simulated account: an unknown portfolio is a 404
    let paper = call(&app, Method::POST, "/api/v1/brokers", cookie(&a), Some(json!({"venue": "paper", "environment": "paper", "label": "sim", "initial_cash": "1000"}))).await;
    assert_eq!(paper.status, StatusCode::CREATED, "{}", paper.body);
    let pid = paper.body["id"].as_str().unwrap();
    let p = call(
        &app,
        Method::POST,
        &format!("/api/v1/brokers/{pid}/execute"),
        cookie(&a),
        Some(json!({"portfolio_id": "missing", "submit": false})),
    )
    .await;
    assert_eq!(p.status, StatusCode::NOT_FOUND);

    // secrets are write-only
    assert_eq!(
        call(
            &app,
            Method::PUT,
            "/api/v1/secrets/llm.GEMINI_API_KEY",
            cookie(&a),
            Some(json!({"value": "abc"}))
        )
        .await
        .status,
        StatusCode::NO_CONTENT
    );
    let list = call(&app, Method::GET, "/api/v1/secrets", cookie(&a), None).await;
    assert_eq!(list.body[0]["name"], "llm.GEMINI_API_KEY");
    assert!(list.body[0].get("value").is_none());

    // logout kills the session
    assert_eq!(
        call(
            &app,
            Method::POST,
            "/api/v1/auth/logout",
            cookie(&a),
            Some(json!({}))
        )
        .await
        .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        call(&app, Method::GET, "/api/v1/auth/me", cookie(&a), None)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
}
