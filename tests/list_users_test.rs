//! Project-aware routing of `leantime_list_users`: administration roster or
//! project-scoped users depending on role/project context (SPEC-023 follow-up).

use std::sync::Arc;

use mockito::Server;
use serde_json::{json, Value};
use tokio::sync::Mutex;

use leantmcp::client::LeantimeClient;
use leantmcp::tools;

type ClientRef = Arc<Mutex<LeantimeClient>>;

fn get_tool(name: &str) -> tools::Tool {
    tools::create_registry()
        .into_iter()
        .find(|t| t.name == name)
        .unwrap_or_else(|| panic!("tool {name} not found"))
}

async fn call_with(client: ClientRef, name: &str, args: Value) -> Value {
    let tool = get_tool(name);
    (tool.handler)(args, client).await
}

async fn call(name: &str, args: Value, url: &str) -> Value {
    let client: ClientRef = Arc::new(Mutex::new(LeantimeClient::new(url, "test-key")));
    call_with(client, name, args).await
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

const USERS_GET_ALL: &str = "leantime.rpc.users.getAll";
const PROJECTS_GET_ALL: &str = "leantime.rpc.Projects.getAll";
const PROJECT_USERS: &str = "leantime.rpc.projects.getUsersAssignedToProject";

#[tokio::test]
async fn admin_roster_unchanged_without_project_id() {
    let mut server = Server::new_async().await;
    let roster = mock_rpc(
        &mut server,
        USERS_GET_ALL,
        rpc_ok(json!([
            {"id": "1", "firstname": "Ada", "lastname": "Lovelace"},
            {"id": "2", "firstname": "Bob", "lastname": "X"}
        ])),
    )
    .await
    .expect(1);

    let r = call("leantime_list_users", json!({}), &server.url()).await;
    let (is_err, parsed) = parse(&r);
    assert!(!is_err, "{parsed}");
    assert_eq!(
        parsed,
        json!([
            {"id": "1", "name": "Ada Lovelace"},
            {"id": "2", "name": "Bob X"}
        ])
    );
    roster.assert();
}

#[tokio::test]
async fn explicit_project_id_uses_project_scope_without_roster_call() {
    let mut server = Server::new_async().await;
    let roster = server
        .mock("POST", "/api/jsonrpc")
        .match_body(method_is(USERS_GET_ALL))
        .expect(0)
        .with_status(200)
        .with_body(rpc_ok(json!([])))
        .create_async()
        .await;
    let project = server
        .mock("POST", "/api/jsonrpc")
        .match_body(mockito::Matcher::PartialJsonString(
            json!({"method": PROJECT_USERS, "params": {"projectId": "7"}}).to_string(),
        ))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_ok(json!([
            {"id": "1", "firstname": "Ada", "lastname": "Lovelace", "projectRole": "manager"}
        ])))
        .expect(1)
        .create_async()
        .await;

    let r = call(
        "leantime_list_users",
        json!({"projectId": "7"}),
        &server.url(),
    )
    .await;
    let (is_err, parsed) = parse(&r);
    assert!(!is_err, "{parsed}");
    assert_eq!(
        parsed,
        json!([{"id": "1", "name": "Ada Lovelace", "role": "manager"}])
    );
    roster.assert();
    project.assert();
}

#[tokio::test]
async fn denied_roster_single_visible_project_routes_to_its_users() {
    let mut server = Server::new_async().await;
    let roster = mock_rpc(
        &mut server,
        USERS_GET_ALL,
        rpc_err(-32001, "You are not allowed to perform this action."),
    )
    .await
    .expect(1);
    let projects = mock_rpc(
        &mut server,
        PROJECTS_GET_ALL,
        rpc_ok(json!([{"id": "7", "name": "ProxyDeal"}])),
    )
    .await
    .expect(1);
    let project = server
        .mock("POST", "/api/jsonrpc")
        .match_body(mockito::Matcher::PartialJsonString(
            json!({"method": PROJECT_USERS, "params": {"projectId": "7"}}).to_string(),
        ))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_ok(json!([
            {"id": "2", "firstname": "Lead", "lastname": "Agent", "projectRole": "editor"}
        ])))
        .expect(1)
        .create_async()
        .await;

    let r = call("leantime_list_users", json!({}), &server.url()).await;
    let (is_err, parsed) = parse(&r);
    assert!(!is_err, "{parsed}");
    assert_eq!(
        parsed,
        json!([{"id": "2", "name": "Lead Agent", "role": "editor"}])
    );
    roster.assert();
    projects.assert();
    project.assert();
}

#[tokio::test]
async fn denied_roster_multiple_projects_lists_visible_projects() {
    let mut server = Server::new_async().await;
    let _roster = mock_rpc(
        &mut server,
        USERS_GET_ALL,
        rpc_err(-32001, "You are not allowed to perform this action."),
    )
    .await;
    let _projects = mock_rpc(
        &mut server,
        PROJECTS_GET_ALL,
        rpc_ok(json!([
            {"id": "4", "name": "Modularbase"},
            {"id": "7", "name": "ProxyDeal"}
        ])),
    )
    .await;
    let never = server
        .mock("POST", "/api/jsonrpc")
        .match_body(method_is(PROJECT_USERS))
        .expect(0)
        .create_async()
        .await;

    let r = call("leantime_list_users", json!({}), &server.url()).await;
    let (is_err, parsed) = parse(&r);
    assert!(is_err, "{parsed}");
    let text = parsed.as_str().unwrap_or("");
    assert!(text.contains("permission denied"), "{text}");
    assert!(text.contains("Administrator"), "{text}");
    assert!(text.contains("Visible projects"), "{text}");
    assert!(text.contains("4 (Modularbase)"), "{text}");
    assert!(text.contains("7 (ProxyDeal)"), "{text}");
    assert!(text.contains("projectId"), "{text}");
    never.assert();
}

#[tokio::test]
async fn denied_roster_zero_visible_projects_is_actionable() {
    let mut server = Server::new_async().await;
    let _roster = mock_rpc(
        &mut server,
        USERS_GET_ALL,
        rpc_err(-32001, "You are not allowed to perform this action."),
    )
    .await;
    let _projects = mock_rpc(&mut server, PROJECTS_GET_ALL, rpc_ok(json!([]))).await;

    let r = call("leantime_list_users", json!({}), &server.url()).await;
    let (is_err, parsed) = parse(&r);
    assert!(is_err, "{parsed}");
    let text = parsed.as_str().unwrap_or("");
    assert!(text.contains("permission denied"), "{text}");
    assert!(text.contains("No project is visible"), "{text}");
    assert!(text.contains("Company Settings"), "{text}");
}

#[tokio::test]
async fn project_scope_denial_is_actionable() {
    let mut server = Server::new_async().await;
    let roster = server
        .mock("POST", "/api/jsonrpc")
        .match_body(method_is(USERS_GET_ALL))
        .expect(0)
        .with_status(200)
        .with_body(rpc_ok(json!([])))
        .create_async()
        .await;
    let project = mock_rpc(
        &mut server,
        PROJECT_USERS,
        rpc_err(-32001, "You are not allowed to perform this action."),
    )
    .await
    .expect(1);

    let r = call(
        "leantime_list_users",
        json!({"projectId": "7"}),
        &server.url(),
    )
    .await;
    let (is_err, parsed) = parse(&r);
    assert!(is_err, "{parsed}");
    let text = parsed.as_str().unwrap_or("");
    assert!(text.contains("permission denied"), "{text}");
    assert!(text.contains("tick it in Company Settings"), "{text}");
    assert!(text.contains("project"), "{text}");
    roster.assert();
    project.assert();
}

#[tokio::test]
async fn roster_failure_is_memoized_across_calls() {
    let mut server = Server::new_async().await;
    let roster = mock_rpc(
        &mut server,
        USERS_GET_ALL,
        rpc_err(-32001, "You are not allowed to perform this action."),
    )
    .await
    .expect(1); // once per process, not per call
    let projects = mock_rpc(
        &mut server,
        PROJECTS_GET_ALL,
        rpc_ok(json!([{"id": "7", "name": "ProxyDeal"}])),
    )
    .await
    .expect(2);
    let project = server
        .mock("POST", "/api/jsonrpc")
        .match_body(mockito::Matcher::PartialJsonString(
            json!({"method": PROJECT_USERS, "params": {"projectId": "7"}}).to_string(),
        ))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_ok(
            json!([{"id": "2", "firstname": "Lead", "lastname": ""}]),
        ))
        .expect(2)
        .create_async()
        .await;

    let client: ClientRef = Arc::new(Mutex::new(LeantimeClient::new(&server.url(), "test-key")));
    for _ in 0..2 {
        let r = call_with(client.clone(), "leantime_list_users", json!({})).await;
        let (is_err, parsed) = parse(&r);
        assert!(!is_err, "{parsed}");
        assert_eq!(parsed[0]["id"], json!("2"));
    }
    roster.assert();
    projects.assert();
    project.assert();
}

#[tokio::test]
async fn list_project_users_keeps_its_shape_and_actionable_denial() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("POST", "/api/jsonrpc")
        .match_body(mockito::Matcher::PartialJsonString(
            json!({"method": PROJECT_USERS, "params": {"projectId": "7"}}).to_string(),
        ))
        .with_status(200)
        .with_header("Content-Type", "application/json")
        .with_body(rpc_ok(json!([
            {"id": "1", "firstname": "Ada", "lastname": "Lovelace", "projectRole": "manager"},
            {"id": "2", "firstname": "Bob", "lastname": null}
        ])))
        .create_async()
        .await;

    let r = call(
        "leantime_list_project_users",
        json!({"projectId": "7"}),
        &server.url(),
    )
    .await;
    let (is_err, parsed) = parse(&r);
    assert!(!is_err, "{parsed}");
    assert_eq!(
        parsed,
        json!([
            {"id": "1", "name": "Ada Lovelace", "role": "manager"},
            {"id": "2", "name": "Bob"}
        ])
    );
    m.assert();

    let mut server2 = Server::new_async().await;
    let denied = mock_rpc(
        &mut server2,
        PROJECT_USERS,
        rpc_err(-32001, "You are not allowed to perform this action."),
    )
    .await;
    let r = call(
        "leantime_list_project_users",
        json!({"projectId": "7"}),
        &server2.url(),
    )
    .await;
    let (is_err, parsed) = parse(&r);
    assert!(is_err, "{parsed}");
    let text = parsed.as_str().unwrap_or("");
    assert!(text.contains("permission denied"), "{text}");
    assert!(text.contains("tick it in Company Settings"), "{text}");
    denied.assert();
}
