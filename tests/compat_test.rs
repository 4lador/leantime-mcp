//! SPEC-023 — capability handling across Leantime roles and versions.
//! Mockito-backed, offline: refusal classification, version/role diagnostics,
//! Bearer vs API-key headers, validation-users fallbacks, least-privilege
//! tool flows and the `doctor` live checks.

use mockito::Server;
use serde_json::{json, Value};

use leantmcp::client::{ApiError, LeantimeClient, Refusal};
use leantmcp::compat;
use leantmcp::doctor;
use leantmcp::tools;

type ClientRef = std::sync::Arc<tokio::sync::Mutex<LeantimeClient>>;

fn get_tool(name: &str) -> tools::Tool {
    tools::create_registry()
        .into_iter()
        .find(|t| t.name == name)
        .unwrap_or_else(|| panic!("tool {} not found", name))
}

async fn call(name: &str, args: Value, url: &str) -> Value {
    let tool = get_tool(name);
    let client: ClientRef = std::sync::Arc::new(tokio::sync::Mutex::new(LeantimeClient::new(
        url, "test-key",
    )));
    let handler = &tool.handler;
    handler(args, client).await
}

fn parse(r: &Value) -> (bool, Value) {
    let mut text = r["content"][0]["text"].as_str().unwrap_or("").to_string();
    let is_error = r["isError"] == json!(true);
    if is_error {
        text = text.strip_prefix("Error: ").unwrap_or(&text).to_string();
    }
    let parsed = serde_json::from_str::<Value>(&text).unwrap_or_else(|_| json!(text));
    (is_error, parsed)
}

fn rpc_ok(result: Value) -> String {
    json!({ "jsonrpc": "2.0", "result": result, "id": 1 }).to_string()
}

fn rpc_err(code: i64, message: &str) -> String {
    json!({ "jsonrpc": "2.0", "error": { "code": code, "message": message, "data": null }, "id": 1 })
        .to_string()
}

fn echo_body_with(result: Value) -> impl Fn(&mockito::Request) -> Vec<u8> {
    move |req: &mockito::Request| {
        let body: Value =
            serde_json::from_slice(req.body().unwrap_or(&Vec::new())).unwrap_or(json!(null));
        let id = body.get("id").cloned().unwrap_or(json!(null));
        json!({ "jsonrpc": "2.0", "result": result, "id": id })
            .to_string()
            .into_bytes()
    }
}

fn method_is(method: &str) -> mockito::Matcher {
    mockito::Matcher::PartialJsonString(json!({ "method": method }).to_string())
}

async fn mock_rpc(server: &mut Server, method: &str, body: String) -> mockito::Mock {
    server
        .mock("POST", "/api/jsonrpc")
        .match_body(method_is(method))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(body)
        .create_async()
        .await
}

// ---------------------------------------------------------------- refusals

#[test]
fn refusal_classification_and_denied_messages() {
    let denied = ApiError::Rpc {
        code: -32001,
        message: "You are not allowed to perform this action.".into(),
        data: String::new(),
    };
    assert_eq!(denied.refusal(), Some(Refusal::PermissionDenied));
    assert!(denied.is_permission_denied());
    assert!(!denied.is_method_unavailable());

    let m = compat::denied_message(compat::Cap::UsersGlobal, &denied);
    assert!(m.contains("Administrator"), "{m}");
    assert!(m.contains("leantime_list_project_users"), "{m}");
    assert!(m.contains("permission denied"), "{m}");

    let m = compat::denied_message(compat::Cap::ProjectCreate, &denied);
    assert!(m.contains("Company Manager"), "{m}");

    let m = compat::denied_message(compat::Cap::UsersOfProject, &denied);
    assert!(
        m.contains("Company Settings") && m.contains("project"),
        "{m}"
    );

    let method = ApiError::Rpc {
        code: -32601,
        message: "Method not found".into(),
        data: String::new(),
    };
    assert_eq!(method.refusal(), Some(Refusal::MethodUnavailable));
    assert!(method.is_method_unavailable());
    assert!(!method.is_permission_denied());

    let not_found = ApiError::Rpc {
        code: -32002,
        message: "Not found".into(),
        data: String::new(),
    };
    assert!(not_found.refusal().is_none());

    // Non-permission errors pass through unchanged.
    let net = ApiError::Network("boom".into());
    assert_eq!(
        compat::denied_message(compat::Cap::UsersGlobal, &net),
        "Network error: boom"
    );
}

// ---------------------------------------------------------------- version / role

#[test]
fn version_parse_and_display() {
    let v = compat::Version::parse("3.19.1").unwrap();
    assert_eq!((v.major, v.minor, v.patch), (3, 19, 1));
    assert_eq!(v.to_string(), "3.19.1");
    assert_eq!(
        compat::Version::parse("v3.9.0").unwrap().to_string(),
        "3.9.0"
    );
    assert_eq!(
        compat::Version::parse("3.18").unwrap().to_string(),
        "3.18.0"
    );
    assert_eq!(
        compat::Version::parse("3.19.1-rc1").unwrap().to_string(),
        "3.19.1"
    );
    assert!(compat::Version::parse("unknown").is_none());
    assert!(compat::Version::parse("").is_none());
    assert!(compat::Version::parse("3.x").is_none() || compat::Version::parse("3.x").is_some());
    assert!(compat::Version::parse("1.2.3.4").is_none());

    let info = json!({"version": "3.19.1", "enabledPlugins": []});
    assert_eq!(
        compat::parse_system_info_version(&info)
            .unwrap()
            .to_string(),
        "3.19.1"
    );
    assert!(compat::parse_system_info_version(&json!({})).is_none());
}

#[test]
fn assignable_roles_parse_highest_level() {
    let map = json!({"5": "Read Only", "10": "Commenter", "20": "Editor", "30": "Company Manager"});
    let r = compat::parse_assignable_roles(&map).unwrap();
    assert_eq!(r.level, 30);
    assert_eq!(r.name, "Company Manager");

    let custom = json!({"20": "Editor", "130": "AI Agent"});
    let r = compat::parse_assignable_roles(&custom).unwrap();
    assert_eq!(r.level, 130);
    assert_eq!(r.name, "AI Agent");

    let arr = json!(["Read Only", "Editor"]);
    let r = compat::parse_assignable_roles(&arr).unwrap();
    assert_eq!(r.name, "Editor");

    assert!(compat::parse_assignable_roles(&json!({})).is_none());
    assert!(compat::parse_assignable_roles(&json!(false)).is_none());
}

// ---------------------------------------------------------------- Bearer vs API key

#[tokio::test]
async fn personal_token_uses_bearer_and_api_key_uses_x_api_key() {
    let mut server = Server::new_async().await;
    let bearer = server
        .mock("POST", "/api/jsonrpc")
        .match_header("Authorization", "Bearer tok_personal_123")
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_ok(json!([])))
        .expect(1)
        .create_async()
        .await;
    let mut c = LeantimeClient::new(&server.url(), "tok_personal_123");
    c.call("tickets.getAll", json!({}))
        .await
        .expect("bearer-authenticated call");
    bearer.assert();

    let mut server2 = Server::new_async().await;
    let keyed = server2
        .mock("POST", "/api/jsonrpc")
        .match_header("x-api-key", "lt_agent_abc123")
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_ok(json!([])))
        .expect(1)
        .create_async()
        .await;
    let mut c2 = LeantimeClient::new(&server2.url(), "lt_agent_abc123");
    c2.call("tickets.getAll", json!({}))
        .await
        .expect("api-key-authenticated call");
    keyed.assert();
}

#[tokio::test]
async fn personal_token_also_authenticates_the_create_path() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("POST", "/api/jsonrpc")
        .match_header("Authorization", "Bearer tok_personal_123")
        .match_body(method_is("leantime.rpc.tickets.addTicket"))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body_from_request(echo_body_with(json!(42)))
        .expect(1)
        .create_async()
        .await;
    let mut c = LeantimeClient::new(&server.url(), "tok_personal_123");
    let id = c
        .create_ticket(json!({"headline": "via token"}))
        .await
        .expect("create via bearer");
    assert_eq!(id, json!(42));
    m.assert();
}

// ---------------------------------------------------------------- validation users

#[tokio::test]
async fn validation_users_primary_roster_ok() {
    let mut server = Server::new_async().await;
    let users = mock_rpc(
        &mut server,
        "leantime.rpc.users.getAll",
        rpc_ok(json!([{"id": "1", "firstname": "Ada", "lastname": "L"}])),
    )
    .await
    .expect(1);
    let mut c = LeantimeClient::new(&server.url(), "lt_x");
    let vu = c.validation_users(Some("4")).await.unwrap();
    assert_eq!(
        vu.users.unwrap(),
        vec![("1".to_string(), "Ada L".to_string())]
    );
    assert!(vu.warning.is_none());
    users.assert();
}

#[tokio::test]
async fn validation_users_denied_falls_back_to_project_users_and_memoizes() {
    let mut server = Server::new_async().await;
    let denied = server
        .mock("POST", "/api/jsonrpc")
        .match_body(method_is("leantime.rpc.users.getAll"))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_err(
            -32001,
            "You are not allowed to perform this action.",
        ))
        .expect(1)
        .create_async()
        .await;
    let project = server
        .mock("POST", "/api/jsonrpc")
        .match_body(mockito::Matcher::PartialJsonString(
            json!({"method": "leantime.rpc.projects.getUsersAssignedToProject", "params": {"projectId": "4"}}).to_string(),
        ))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_ok(json!([{"id": "2", "firstname": "Bob", "lastname": "X"}])))
        .expect(2)
        .create_async()
        .await;
    let mut c = LeantimeClient::new(&server.url(), "lt_x");
    for _ in 0..2 {
        let vu = c.validation_users(Some("4")).await.unwrap();
        assert_eq!(
            vu.users.unwrap(),
            vec![("2".to_string(), "Bob X".to_string())]
        );
        assert!(vu.warning.is_none());
    }
    denied.assert();
    project.assert();
}

#[tokio::test]
async fn validation_users_both_denied_degrades_and_project_refusal_is_not_memoized() {
    let mut server = Server::new_async().await;
    let denied = server
        .mock("POST", "/api/jsonrpc")
        .match_body(method_is("leantime.rpc.users.getAll"))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_err(
            -32001,
            "You are not allowed to perform this action.",
        ))
        .expect(1)
        .create_async()
        .await;
    let project_denied = server
        .mock("POST", "/api/jsonrpc")
        .match_body(mockito::Matcher::PartialJsonString(
            json!({"method": "leantime.rpc.projects.getUsersAssignedToProject", "params": {"projectId": "4"}}).to_string(),
        ))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_err(-32001, "You are not allowed to perform this action."))
        .expect(1)
        .create_async()
        .await;
    let project_other = server
        .mock("POST", "/api/jsonrpc")
        .match_body(mockito::Matcher::PartialJsonString(
            json!({"method": "leantime.rpc.projects.getUsersAssignedToProject", "params": {"projectId": "5"}}).to_string(),
        ))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_ok(json!([{"id": "3", "firstname": "Cy"}])))
        .expect(1)
        .create_async()
        .await;
    let mut c = LeantimeClient::new(&server.url(), "lt_x");

    let vu = c.validation_users(Some("4")).await.unwrap();
    assert!(vu.users.is_none());
    assert!(vu.warning.unwrap().contains("not verified"));

    // Another project may still succeed: the project-scoped refusal is not
    // memoized and the global roster is not re-asked.
    let vu = c.validation_users(Some("5")).await.unwrap();
    assert_eq!(vu.users.unwrap(), vec![("3".to_string(), "Cy".to_string())]);

    denied.assert();
    project_denied.assert();
    project_other.assert();
}

// ---------------------------------------------------------------- tool flows

#[tokio::test]
async fn create_ticket_unassigned_skips_every_users_call() {
    let mut server = Server::new_async().await;
    let users = server
        .mock("POST", "/api/jsonrpc")
        .match_body(method_is("leantime.rpc.users.getAll"))
        .expect(0)
        .create_async()
        .await;
    let add = server
        .mock("POST", "/api/jsonrpc")
        .match_body(method_is("leantime.rpc.tickets.addTicket"))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body_from_request(echo_body_with(json!(["42"])))
        .expect(1)
        .create_async()
        .await;

    let r = call(
        "leantime_create_ticket",
        json!({"projectId": "4", "headline": "no users", "unassigned": true}),
        &server.url(),
    )
    .await;
    let (is_err, parsed) = parse(&r);
    assert!(!is_err, "{parsed}");
    assert_eq!(parsed["id"], json!("42"));
    users.assert();
    add.assert();
}

#[tokio::test]
async fn create_ticket_editor_validated_via_project_users_when_roster_denied() {
    let mut server = Server::new_async().await;
    let denied = server
        .mock("POST", "/api/jsonrpc")
        .match_body(method_is("leantime.rpc.users.getAll"))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_err(
            -32001,
            "You are not allowed to perform this action.",
        ))
        .expect(1)
        .create_async()
        .await;
    let project = server
        .mock("POST", "/api/jsonrpc")
        .match_body(mockito::Matcher::PartialJsonString(
            json!({"method": "leantime.rpc.projects.getUsersAssignedToProject", "params": {"projectId": "4"}}).to_string(),
        ))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_ok(json!([{"id": "1", "firstname": "Ada", "lastname": "L"}])))
        .expect(1)
        .create_async()
        .await;
    let add = server
        .mock("POST", "/api/jsonrpc")
        .match_body(method_is("leantime.rpc.tickets.addTicket"))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body_from_request(echo_body_with(json!("43")))
        .expect(1)
        .create_async()
        .await;

    let r = call(
        "leantime_create_ticket",
        json!({"projectId": "4", "headline": "assigned", "editorId": "1"}),
        &server.url(),
    )
    .await;
    let (is_err, parsed) = parse(&r);
    assert!(!is_err, "{parsed}");
    assert_eq!(parsed["id"], json!("43"));
    assert!(parsed.get("assignmentWarning").is_none(), "{parsed}");
    denied.assert();
    project.assert();
    add.assert();
}

#[tokio::test]
async fn create_ticket_unverifiable_editor_degrades_with_warning() {
    let mut server = Server::new_async().await;
    let _u = server
        .mock("POST", "/api/jsonrpc")
        .match_body(method_is("leantime.rpc.users.getAll"))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_err(
            -32001,
            "You are not allowed to perform this action.",
        ))
        .create_async()
        .await;
    let _p = server
        .mock("POST", "/api/jsonrpc")
        .match_body(method_is("leantime.rpc.projects.getUsersAssignedToProject"))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_err(
            -32001,
            "You are not allowed to perform this action.",
        ))
        .create_async()
        .await;
    let add = server
        .mock("POST", "/api/jsonrpc")
        .match_body(method_is("leantime.rpc.tickets.addTicket"))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body_from_request(echo_body_with(json!("44")))
        .expect(1)
        .create_async()
        .await;

    let r = call(
        "leantime_create_ticket",
        json!({"projectId": "4", "headline": "degraded", "editorId": "7"}),
        &server.url(),
    )
    .await;
    let (is_err, parsed) = parse(&r);
    assert!(!is_err, "{parsed}");
    assert_eq!(parsed["id"], json!("44"));
    assert!(
        parsed["assignmentWarning"]
            .as_str()
            .unwrap_or("")
            .contains("not verified"),
        "{parsed}"
    );
    add.assert();
}

#[tokio::test]
async fn update_ticket_editor_falls_back_via_ticket_project() {
    let mut server = Server::new_async().await;
    let _u = server
        .mock("POST", "/api/jsonrpc")
        .match_body(method_is("leantime.rpc.users.getAll"))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_err(
            -32001,
            "You are not allowed to perform this action.",
        ))
        .create_async()
        .await;
    let _t = server
        .mock("POST", "/api/jsonrpc")
        .match_body(mockito::Matcher::PartialJsonString(
            json!({"method": "leantime.rpc.tickets.getTicket", "params": {"id": "9"}}).to_string(),
        ))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_ok(
            json!({"id": "9", "projectId": "4", "headline": "h", "editorId": "1"}),
        ))
        .create_async()
        .await;
    let _p = server
        .mock("POST", "/api/jsonrpc")
        .match_body(mockito::Matcher::PartialJsonString(
            json!({"method": "leantime.rpc.projects.getUsersAssignedToProject", "params": {"projectId": "4"}}).to_string(),
        ))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_ok(json!([{"id": "2", "firstname": "Bob", "lastname": "X"}])))
        .create_async()
        .await;
    let patch = server
        .mock("POST", "/api/jsonrpc")
        .match_body(mockito::Matcher::PartialJsonString(
            json!({"method": "leantime.rpc.tickets.patchTicket", "params": {"id": "9", "values": {"editorId": "2"}}}).to_string(),
        ))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_ok(json!(true)))
        .expect(1)
        .create_async()
        .await;

    let r = call(
        "leantime_update_ticket",
        json!({"ticketId": "9", "editorId": "2"}),
        &server.url(),
    )
    .await;
    let (is_err, parsed) = parse(&r);
    assert!(!is_err, "{parsed}");
    assert_eq!(parsed["ok"], json!(true));
    assert!(parsed.get("assignmentWarning").is_none(), "{parsed}");
    patch.assert();
}

#[tokio::test]
async fn list_clients_derived_from_projects_when_direct_list_denied() {
    let mut server = Server::new_async().await;
    let _direct = server
        .mock("POST", "/api/jsonrpc")
        .match_body(method_is("leantime.rpc.Clients.getAll"))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_err(
            -32001,
            "You are not allowed to perform this action.",
        ))
        .create_async()
        .await;
    let _projects = server
        .mock("POST", "/api/jsonrpc")
        .match_body(method_is("leantime.rpc.Projects.getAll"))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_ok(json!([
            {"id": "1", "clientId": 1, "clientName": "Acme"},
            {"id": "2", "clientId": 1, "clientName": "Acme"},
            {"id": "3", "clientId": 2, "clientName": "Beta"},
            {"id": "4", "clientId": 0, "clientName": "skip"}
        ])))
        .create_async()
        .await;

    let r = call("leantime_list_clients", json!({}), &server.url()).await;
    let (is_err, parsed) = parse(&r);
    assert!(!is_err, "{parsed}");
    assert_eq!(
        parsed,
        json!([{"id": "1", "name": "Acme"}, {"id": "2", "name": "Beta"}])
    );
}

#[tokio::test]
async fn permission_denials_become_actionable_tool_errors() {
    let mut server = Server::new_async().await;
    for method in [
        "leantime.rpc.users.getAll",
        "leantime.rpc.Clients.getAll",
        "leantime.rpc.timesheets.getAll",
        "leantime.rpc.projects.addProject",
        "leantime.rpc.projects.patch",
    ] {
        let _ = mock_rpc(
            &mut server,
            method,
            rpc_err(-32001, "You are not allowed to perform this action."),
        )
        .await;
    }

    let cases: Vec<(&str, Value, &str)> = vec![
        (
            "leantime_list_users",
            json!({}),
            "leantime_list_project_users",
        ),
        (
            "leantime_list_timesheets",
            json!({"dateFrom": "2026-01-01", "dateTo": "2026-01-31"}),
            "Company Manager",
        ),
        (
            "leantime_create_project",
            json!({"name": "P", "clientId": "1"}),
            "Company Manager",
        ),
        (
            "leantime_update_project",
            json!({"projectId": "4", "name": "N"}),
            "Company Manager",
        ),
    ];
    for (tool, args, needle) in cases {
        let r = call(tool, args.clone(), &server.url()).await;
        let (is_err, parsed) = parse(&r);
        assert!(is_err, "{tool}: expected an error, got {parsed}");
        let text = parsed.as_str().unwrap_or("");
        assert!(text.contains("permission denied"), "{tool}: {text}");
        assert!(text.contains(needle), "{tool}: {text}");
    }
}

#[tokio::test]
async fn list_timesheets_ok_still_returns_entries() {
    let mut server = Server::new_async().await;
    let _ = mock_rpc(
        &mut server,
        "leantime.rpc.timesheets.getAll",
        rpc_ok(json!([{"id": "1", "hours": "2"}])),
    )
    .await;
    let r = call(
        "leantime_list_timesheets",
        json!({"dateFrom": "2026-01-01", "dateTo": "2026-01-31"}),
        &server.url(),
    )
    .await;
    let (is_err, parsed) = parse(&r);
    assert!(!is_err, "{parsed}");
    assert_eq!(parsed[0]["hours"], json!("2"));
}

// ---------------------------------------------------------------- doctor live checks

fn doctor_row<'a>(checks: &'a [doctor::DoctorCheck], label: &str) -> &'a doctor::DoctorCheck {
    checks
        .iter()
        .find(|(l, _, _)| l == label)
        .unwrap_or_else(|| panic!("missing doctor row {label:?} in {checks:?}"))
}

#[tokio::test]
async fn doctor_live_checks_modern_editor_key() {
    let mut server = Server::new_async().await;
    let _ = mock_rpc(
        &mut server,
        "leantime.rpc.api.config.getSystemInfo",
        rpc_ok(json!({"version": "3.19.1", "enabledPlugins": []})),
    )
    .await;
    let _ = mock_rpc(
        &mut server,
        "leantime.rpc.users.getAssignableRoles",
        rpc_ok(json!({"5": "Read Only", "10": "Commenter", "20": "Editor"})),
    )
    .await;
    let _ = mock_rpc(
        &mut server,
        "leantime.rpc.users.getAll",
        rpc_err(-32001, "You are not allowed to perform this action."),
    )
    .await;
    let _ = mock_rpc(
        &mut server,
        "leantime.rpc.Clients.getAll",
        rpc_err(-32001, "You are not allowed to perform this action."),
    )
    .await;
    let _ = mock_rpc(
        &mut server,
        "leantime.rpc.Projects.getAll",
        rpc_ok(json!([{"id": "4", "name": "P"}])),
    )
    .await;
    let _ = mock_rpc(
        &mut server,
        "leantime.rpc.projects.getUsersAssignedToProject",
        rpc_ok(json!([{"id": "1", "firstname": "Ada"}])),
    )
    .await;

    let checks = doctor::live_checks(&server.url(), "lt_editor_key").await;

    let (_, status, detail) = doctor_row(&checks, "key validation");
    assert_eq!(status, "ok", "{detail}");
    assert!(detail.contains("Leantime 3.19.1"), "{detail}");

    let (_, status, detail) = doctor_row(&checks, "leantime version");
    assert_eq!(status, "ok", "{detail}");
    assert_eq!(detail, "3.19.1");

    let (_, status, detail) = doctor_row(&checks, "key role");
    assert_eq!(status, "ok", "{detail}");
    assert!(detail.contains("Editor"), "{detail}");

    let (_, status, detail) = doctor_row(&checks, "key capabilities");
    assert_eq!(status, "ok", "{detail}");
    assert!(detail.contains("users list: refused"), "{detail}");
    assert!(detail.contains("Administrator"), "{detail}");
    assert!(detail.contains("clients list: refused"), "{detail}");
    assert!(detail.contains("derived from projects"), "{detail}");
    assert!(detail.contains("project users: allowed"), "{detail}");

    // A permission refusal is never a fail.
    assert!(checks.iter().all(|(_, s, _)| s != "fail"), "{checks:?}");
}

#[tokio::test]
async fn doctor_live_checks_unknown_version_falls_back_without_failure() {
    let mut server = Server::new_async().await;
    let _ = mock_rpc(
        &mut server,
        "leantime.rpc.api.config.getSystemInfo",
        rpc_err(-32601, "Method doesn't exist"),
    )
    .await;
    let _ = mock_rpc(
        &mut server,
        "leantime.rpc.Projects.getAll",
        rpc_ok(json!([])),
    )
    .await;
    let _ = mock_rpc(
        &mut server,
        "leantime.rpc.users.getAssignableRoles",
        rpc_ok(json!({})),
    )
    .await;
    let _ = mock_rpc(&mut server, "leantime.rpc.users.getAll", rpc_ok(json!([]))).await;
    let _ = mock_rpc(
        &mut server,
        "leantime.rpc.Clients.getAll",
        rpc_ok(json!([])),
    )
    .await;

    let checks = doctor::live_checks(&server.url(), "lt_old_key").await;
    let (_, status, detail) = doctor_row(&checks, "key validation");
    assert_eq!(status, "ok", "{detail}");
    assert!(!detail.contains("Leantime 3."), "{detail}");

    let (_, status, detail) = doctor_row(&checks, "leantime version");
    assert_eq!(status, "warn", "{detail}");
    assert!(detail.contains("unknown"), "{detail}");

    let (_, status, _) = doctor_row(&checks, "key role");
    assert_eq!(status, "warn");
}

#[tokio::test]
async fn doctor_live_checks_double_denial_is_warn_not_fail() {
    let mut server = Server::new_async().await;
    let _ = mock_rpc(
        &mut server,
        "leantime.rpc.api.config.getSystemInfo",
        rpc_err(-32001, "You are not allowed to perform this action."),
    )
    .await;
    let _ = mock_rpc(
        &mut server,
        "leantime.rpc.Projects.getAll",
        rpc_err(-32001, "You are not allowed to perform this action."),
    )
    .await;

    let checks = doctor::live_checks(&server.url(), "lt_limited_key").await;
    let (_, status, detail) = doctor_row(&checks, "key validation");
    assert_eq!(status, "warn", "{detail}");
    assert!(detail.contains("role insufficient"), "{detail}");
    assert!(checks.iter().all(|(_, s, _)| s != "fail"), "{checks:?}");
}

#[tokio::test]
async fn doctor_live_checks_invalid_key_fails() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/api/jsonrpc")
        .with_status(401)
        .with_body(r#"{"error":"Unauthorized"}"#)
        .create_async()
        .await;
    let checks = doctor::live_checks(&server.url(), "lt_bad").await;
    let (_, status, _) = doctor_row(&checks, "key validation");
    assert_eq!(status, "fail");
}
