use std::sync::Arc;

use reqwest::Method;
use serde_json::{Value, json};

use super::*;
use crate::rest::testing::{Fake, fake};

const BASE: &str = "https://acme.atlassian.net";

fn path_of(request: &Request) -> String {
    request.url.replace(&format!("{BASE}/rest/api/3"), "")
}

/// Answers a request with the first route whose key prefixes its path. A null
/// value is an empty 204.
fn routes(routes: Vec<(&'static str, Value)>) -> Arc<Fake> {
    fake(move |request| {
        let path = path_of(request);
        match routes.iter().find(|(key, _)| path.starts_with(key)) {
            Some((_, Value::Null)) => (204, Value::Null),
            Some((_, value)) => (200, value.clone()),
            None => (404, json!("not found")),
        }
    })
}

fn client(transport: Arc<Fake>) -> JiraClient {
    JiraClient::with_transport(BASE, "me@acme.com", "token", transport).unwrap()
}

fn issue_fields(overrides: Value) -> Value {
    let mut fields = json!({
        "summary": "Fix the login bug",
        "status": { "name": "In Progress", "statusCategory": { "key": "indeterminate" } },
        "labels": ["backend", "urgent"],
        "assignee": { "displayName": "Jane Dev", "accountId": "acc-1" },
        "reporter": { "displayName": "Sam Report" },
        "issuetype": { "name": "Bug" },
        "priority": { "name": "High" },
        "created": "2026-01-01T00:00:00.000Z",
        "updated": "2026-01-02T00:00:00.000Z",
        "project": { "key": "PROJ", "name": "My Project" },
    });
    for (key, value) in overrides.as_object().unwrap() {
        fields[key] = value.clone();
    }
    fields
}

fn adf(text: &str) -> Value {
    json!({ "version": 1, "type": "doc", "content": [
        { "type": "paragraph", "content": [{ "type": "text", "text": text }] },
    ] })
}

#[test]
fn accepts_https_atlassian_sites() {
    assert!(is_allowed_jira_base_url("https://acme.atlassian.net"));
}

#[test]
fn rejects_http_and_non_atlassian_hosts() {
    for url in [
        "http://acme.atlassian.net",
        "https://evil.example.com",
        "not a url",
        "https://atlassian.net.evil.com",
        "https://evilatlassian.net",
    ] {
        assert!(!is_allowed_jira_base_url(url), "{url}");
    }
}

#[test]
fn builds_a_client_only_from_complete_and_allowed_config() {
    let build = |url| jira_client_from_config(url, Some("me@acme.com"), Some("t"));
    assert!(build(Some(BASE)).is_some());
    assert!(build(Some("https://evil.example.com")).is_none());
    assert!(build(None).is_none());
    assert!(jira_client_from_config(Some(BASE), Some(""), Some("t")).is_none());
}

#[tokio::test]
async fn shapes_a_search_hit_into_a_summary() {
    let fake = routes(vec![(
        "/search/jql",
        json!({ "issues": [{ "key": "PROJ-45", "fields": issue_fields(json!({})) }] }),
    )]);
    let issues = client(fake.clone())
        .search_issues("assignee = currentUser()", None)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&issues[0]).unwrap(),
        json!({
            "provider": "jira", "sourceKey": "PROJ", "sourceLabel": "My Project",
            "externalId": "PROJ-45", "displayId": "PROJ-45", "title": "Fix the login bug",
            "url": "https://acme.atlassian.net/browse/PROJ-45", "state": "open",
            "author": "Sam Report", "assignees": ["Jane Dev"],
            "labels": [{ "name": "backend", "color": null }, { "name": "urgent", "color": null }],
            "createdAt": "2026-01-01T00:00:00.000Z", "updatedAt": "2026-01-02T00:00:00.000Z",
            "commentCount": 0, "statusName": "In Progress", "statusCategory": "in_progress",
            "issueType": "Bug",
        })
    );
    assert!(
        path_of(&fake.requests()[0])
            .starts_with("/search/jql?jql=assignee+%3D+currentUser%28%29&maxResults=50&fields=")
    );
}

#[tokio::test]
async fn maps_a_done_status_category_to_closed_state() {
    let done = json!({ "status": { "name": "Done", "statusCategory": { "key": "done" } } });
    let fake = routes(vec![(
        "/search/jql",
        json!({ "issues": [{ "key": "PROJ-9", "fields": issue_fields(done) }] }),
    )]);
    let issues = client(fake).search_issues("x", None).await.unwrap();
    assert_eq!(issues[0].state, "closed");
    assert_eq!(issues[0].status_category.as_deref(), Some("done"));
}

#[tokio::test]
async fn derives_the_project_key_from_the_issue_key() {
    let fake = routes(vec![(
        "/search/jql",
        json!({ "issues": [{ "key": "ABC-7", "fields": issue_fields(json!({ "project": null })) }] }),
    )]);
    let issues = client(fake).search_issues("x", None).await.unwrap();
    assert_eq!(issues[0].source_key, "ABC");
    assert_eq!(issues[0].source_label, "ABC");
}

#[tokio::test]
async fn assembles_full_detail_with_comments_links_and_transitions() {
    let fields = issue_fields(json!({
        "description": adf("Details here"),
        "issuelinks": [{
            "type": { "inward": "is blocked by", "outward": "blocks" },
            "inwardIssue": { "key": "PROJ-10", "fields": {
                "summary": "Blocker",
                "status": { "name": "To Do", "statusCategory": { "key": "new" } },
                "issuetype": { "name": "Task" },
            } },
        }],
    }));
    let fake = routes(vec![
        (
            "/issue/PROJ-45?fields",
            json!({ "key": "PROJ-45", "fields": fields }),
        ),
        (
            "/issue/PROJ-45/comment",
            json!({ "comments": [{ "author": { "displayName": "Sam" }, "body": adf("a note"),
                "created": "2026-01-03T00:00:00.000Z" }] }),
        ),
        (
            "/issue/PROJ-45/transitions",
            json!({ "transitions": [{ "id": "31", "name": "Done",
                "to": { "name": "Done", "statusCategory": { "key": "done" } } }] }),
        ),
    ]);
    let detail = client(fake).issue_detail("PROJ-45").await.unwrap();
    let detail = serde_json::to_value(detail).unwrap();
    assert_eq!(detail["body"], "Details here");
    assert_eq!(detail["reporter"], "Sam Report");
    assert_eq!(detail["assignee"], "Jane Dev");
    assert_eq!(detail["assigneeAccountId"], "acc-1");
    assert_eq!(detail["priority"], "High");
    assert_eq!(detail["statusName"], "In Progress");
    assert_eq!(detail["commentCount"], 1);
    assert_eq!(
        detail["comments"],
        json!([{ "author": "Sam", "body": "a note", "createdAt": "2026-01-03T00:00:00.000Z" }])
    );
    assert_eq!(
        detail["linkedIssues"],
        json!([{ "key": "PROJ-10", "summary": "Blocker", "statusName": "To Do",
            "statusCategory": "todo", "linkType": "is blocked by", "issueType": "Task",
            "url": "https://acme.atlassian.net/browse/PROJ-10" }])
    );
    assert_eq!(
        detail["transitions"],
        json!([{ "id": "31", "name": "Done", "toStatusName": "Done", "toStatusCategory": "done" }])
    );
}

#[tokio::test]
async fn labels_an_outward_link_with_the_outward_relationship() {
    let fields = issue_fields(json!({ "issuelinks": [{
        "type": { "inward": "is blocked by", "outward": "blocks" },
        "outwardIssue": { "key": "PROJ-2", "fields": {
            "summary": "Downstream",
            "status": { "name": "Done", "statusCategory": { "key": "done" } },
        } },
    }] }));
    let fake = routes(vec![
        (
            "/issue/PROJ-1?fields",
            json!({ "key": "PROJ-1", "fields": fields }),
        ),
        ("/issue/PROJ-1/comment", json!({ "comments": [] })),
        ("/issue/PROJ-1/transitions", json!({ "transitions": [] })),
    ]);
    let detail = client(fake).issue_detail("PROJ-1").await.unwrap();
    let link = &detail.linked_issues[0];
    assert_eq!(
        (link.key.as_str(), link.link_type.as_str()),
        ("PROJ-2", "blocks")
    );
    assert_eq!(link.status_category, JiraStatusCategory::Done);
}

#[tokio::test]
async fn puts_the_assignee_account_id_or_null() {
    let fake = routes(vec![("/issue/PROJ-1/assignee", Value::Null)]);
    let jira = client(fake.clone());
    jira.assign("PROJ-1", Some("acc-9")).await.unwrap();
    jira.assign("PROJ-1", None).await.unwrap();
    let requests = fake.requests();
    assert_eq!(requests[0].method, Method::PUT);
    assert_eq!(path_of(&requests[0]), "/issue/PROJ-1/assignee");
    assert_eq!(requests[0].json(), json!({ "accountId": "acc-9" }));
    assert_eq!(requests[1].json(), json!({ "accountId": null }));
}

#[tokio::test]
async fn posts_a_transition_by_id() {
    let fake = routes(vec![("/issue/PROJ-1/transitions", Value::Null)]);
    client(fake.clone())
        .transition_issue("PROJ-1", "31")
        .await
        .unwrap();
    let request = &fake.requests()[0];
    assert_eq!(request.method, Method::POST);
    assert_eq!(request.json(), json!({ "transition": { "id": "31" } }));
}

#[tokio::test]
async fn sends_only_the_fields_given_converting_the_description_to_adf() {
    let fake = routes(vec![("/issue/PROJ-1", Value::Null)]);
    let jira = client(fake.clone());
    let update = JiraFieldUpdate {
        summary: Some("New title".into()),
        labels: Some(vec!["a".into(), "b".into()]),
        ..Default::default()
    };
    jira.update_fields("PROJ-1", &update).await.unwrap();
    let update = JiraFieldUpdate {
        description: Some("Hello".into()),
        ..Default::default()
    };
    jira.update_fields("PROJ-1", &update).await.unwrap();
    let requests = fake.requests();
    assert_eq!(requests[0].method, Method::PUT);
    assert_eq!(
        requests[0].json(),
        json!({ "fields": { "summary": "New title", "labels": ["a", "b"] } })
    );
    assert_eq!(requests[1].json()["fields"]["description"], adf("Hello"));
}

#[tokio::test]
async fn posts_a_comment_as_adf_and_shapes_the_response() {
    let fake = routes(vec![(
        "/issue/PROJ-1/comment",
        json!({ "author": { "displayName": "Me" }, "body": adf("hi"),
            "created": "2026-01-05T00:00:00.000Z" }),
    )]);
    let comment = client(fake.clone())
        .add_comment("PROJ-1", "hi")
        .await
        .unwrap();
    assert_eq!(fake.requests()[0].json(), json!({ "body": adf("hi") }));
    assert_eq!(
        (comment.author.as_str(), comment.body.as_str()),
        ("Me", "hi")
    );
    assert_eq!(comment.created_at, "2026-01-05T00:00:00.000Z");
}

#[tokio::test]
async fn surfaces_jira_error_messages_on_a_failed_request() {
    let fake = fake(|_| {
        (
            400,
            json!({ "errorMessages": ["Field 'summary' is required"] }),
        )
    });
    let update = JiraFieldUpdate {
        summary: Some("x".into()),
        ..Default::default()
    };
    let error = client(fake)
        .update_fields("PROJ-1", &update)
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "jira PUT /issue/PROJ-1 -> 400: Field 'summary' is required"
    );
}

#[tokio::test]
async fn sends_no_request_when_given_no_fields() {
    let fake = routes(vec![]);
    client(fake.clone())
        .update_fields("PROJ-1", &JiraFieldUpdate::default())
        .await
        .unwrap();
    assert_eq!(fake.count(), 0);
}

fn new_issue(description: Option<&str>) -> NewJiraIssue {
    NewJiraIssue {
        project_key: "PROJ".into(),
        summary: "New one".into(),
        description: description.map(Into::into),
        issue_type_name: "Task".into(),
    }
}

fn creating() -> Arc<Fake> {
    routes(vec![
        // The longer key first, so the summary read doesn't match "/issue".
        (
            "/issue/PROJ-5",
            json!({ "key": "PROJ-5", "fields": issue_fields(json!({})) }),
        ),
        ("/issue", json!({ "key": "PROJ-5" })),
    ])
}

#[tokio::test]
async fn creates_an_issue_then_fetches_its_summary() {
    let fake = creating();
    let created = client(fake.clone())
        .create_issue(&new_issue(Some("hi")))
        .await
        .unwrap();
    let request = &fake.requests()[0];
    assert_eq!(request.method, Method::POST);
    let fields = &request.json()["fields"];
    assert_eq!(fields["project"], json!({ "key": "PROJ" }));
    assert_eq!(fields["issuetype"], json!({ "name": "Task" }));
    assert_eq!(fields["description"], adf("hi"));
    assert_eq!(created.external_id, "PROJ-5");
    assert_eq!(created.provider, IssueProvider::Jira);
}

#[tokio::test]
async fn omits_the_description_field_when_none_is_provided() {
    let fake = creating();
    client(fake.clone())
        .create_issue(&new_issue(None))
        .await
        .unwrap();
    assert!(
        fake.requests()[0].json()["fields"]
            .get("description")
            .is_none()
    );
}

#[tokio::test]
async fn lists_projects_issue_types_and_assignable_users() {
    let fake = routes(vec![
        (
            "/project/search",
            json!({ "values": [{ "id": 1, "key": "A", "name": "Alpha" }, { "id": "2", "key": "B" }] }),
        ),
        (
            "/project/A",
            json!({ "issueTypes": [{ "id": "10", "name": "Bug" }] }),
        ),
        (
            "/user/assignable/search?issueKey=A-1&query=j+d&maxResults=20",
            json!([{ "accountId": "acc", "displayName": "J D" }]),
        ),
    ]);
    let jira = client(fake);
    assert_eq!(
        serde_json::to_value(jira.list_projects().await.unwrap()).unwrap(),
        json!([{ "id": "1", "key": "A", "name": "Alpha" }, { "id": "2", "key": "B", "name": "B" }])
    );
    assert_eq!(
        serde_json::to_value(jira.project_issue_types("A").await.unwrap()).unwrap(),
        json!([{ "id": "10", "name": "Bug", "subtask": false }])
    );
    assert_eq!(
        serde_json::to_value(jira.search_assignable_users("A-1", "j d").await.unwrap()).unwrap(),
        json!([{ "accountId": "acc", "displayName": "J D", "email": null }])
    );
}

#[tokio::test]
async fn sends_the_email_and_token_and_rejects_an_empty_read() {
    let fake = routes(vec![("/search/jql", Value::Null)]);
    assert!(client(fake.clone()).assigned_to_me().await.is_err());
    // base64("me@acme.com:token")
    assert_eq!(
        fake.requests()[0].headers["authorization"],
        "Basic bWVAYWNtZS5jb206dG9rZW4="
    );
}

#[tokio::test]
async fn includes_per_field_errors_in_the_message() {
    let fake = fake(|_| (400, json!({ "errors": { "labels": "no spaces" } })));
    let error = client(fake).assign("PROJ-1", None).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "jira PUT /issue/PROJ-1/assignee -> 400: no spaces"
    );
}
