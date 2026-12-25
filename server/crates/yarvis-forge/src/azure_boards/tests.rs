use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use reqwest::Method;
use serde_json::{Value, json};

use super::*;
use crate::rest::testing::{Fake, fake};

// Each test uses its own org so the process-wide caches can't leak a previous
// test's answer.
fn next_org() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    format!(
        "https://dev.azure.com/acme{}",
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// Answers by the path after the org URL, with or without a method in front.
/// A `{ "status": n }` value is an error response.
fn routes(org: &str, routes: Vec<(&'static str, Value)>) -> Arc<Fake> {
    let org = org.to_string();
    fake(move |request| {
        let url = request.url.replace(&org, "");
        let path = url.split('?').next().unwrap();
        let with_method = format!("{} {path}", request.method);
        let find = |wanted: &str| routes.iter().find(|(key, _)| *key == wanted);
        match find(&with_method).or_else(|| find(path)) {
            Some((_, value)) => match value["status"].as_u64() {
                Some(status) => (status as u16, json!({ "message": "nope" })),
                None => (200, value.clone()),
            },
            None => (404, json!("not found")),
        }
    })
}

fn client(org: &str, transport: Arc<Fake>) -> AzureBoardsClient {
    AzureBoardsClient::with_transport("pat", org, transport).unwrap()
}

/// A client on an org of its own answering from `entries`.
fn setup(entries: Vec<(&'static str, Value)>) -> (AzureBoardsClient, Arc<Fake>, String) {
    let org = next_org();
    let fake = routes(&org, entries);
    (client(&org, fake.clone()), fake, org)
}

fn content_type(request: &Request) -> &str {
    request.headers["content-type"].to_str().unwrap()
}

fn fields(overrides: Value) -> Value {
    let mut fields = json!({
        "System.Title": "Fix the login bug",
        "System.State": "Active",
        "System.WorkItemType": "Bug",
        "System.AssignedTo": { "displayName": "Jane Dev", "uniqueName": "jane@acme.com" },
        "System.CreatedBy": { "displayName": "Sam Report" },
        "System.CreatedDate": "2026-01-01T00:00:00Z",
        "System.ChangedDate": "2026-01-02T00:00:00Z",
        "System.Tags": "backend; urgent",
        "System.TeamProject": "Web App",
        "System.CommentCount": 2,
    });
    for (key, value) in overrides.as_object().unwrap() {
        fields[key] = value.clone();
    }
    fields
}

fn bug_states() -> Value {
    json!({ "value": [
        { "name": "New", "category": "Proposed" },
        { "name": "Active", "category": "InProgress" },
        { "name": "Resolved", "category": "Resolved" },
        { "name": "Closed", "category": "Completed" },
    ] })
}

const BUG_STATES: &str = "/Web%20App/_apis/wit/workitemtypes/Bug/states";
const COMMENTS: &str = "/Web%20App/_apis/wit/workItems/7/comments";
const ITEM: &str = "/_apis/wit/workitems/7";
const BATCH: &str = "POST /_apis/wit/workitemsbatch";

#[test]
fn folds_azures_categories_onto_three() {
    use BoardsStateCategory::*;
    for (category, expected) in [
        (Some("Proposed"), Todo),
        (Some("InProgress"), InProgress),
        (Some("Resolved"), Done),
        (Some("Completed"), Done),
        (Some("Removed"), Done),
        (None, Todo),
    ] {
        assert_eq!(map_state_category(category), expected, "{category:?}");
    }
}

#[test]
fn guesses_a_category_from_a_built_in_state_name() {
    use BoardsStateCategory::*;
    for (state, expected) in [
        ("closed", Done),
        ("In Progress", InProgress),
        ("in-progress", InProgress),
        ("InProgress", InProgress),
        ("Doing", InProgress),
        ("In  Progress", Todo),
        ("New", Todo),
    ] {
        assert_eq!(guess_state_category(state), expected, "{state}");
    }
}

#[tokio::test]
async fn runs_wiql_then_loads_the_hits_in_order_with_categories() {
    let (client, fake, org) = setup(vec![
        (
            "POST /_apis/wit/wiql",
            json!({ "workItems": [{ "id": 7 }, { "id": 3 }] }),
        ),
        (
            BATCH,
            json!({ "value": [
            { "id": 3, "fields": fields(json!({ "System.State": "New" })) },
            { "id": 7, "fields": fields(json!({})) },
        ] }),
        ),
        (BUG_STATES, bug_states()),
    ]);
    let rows = client.assigned_to_me().await.unwrap();
    assert_eq!(
        serde_json::to_value(&rows[0]).unwrap(),
        json!({
            "provider": "azure", "sourceKey": "Web App", "sourceLabel": "Web App",
            "externalId": "7", "displayId": "#7", "title": "Fix the login bug",
            "url": format!("{org}/Web%20App/_workitems/edit/7"), "state": "open",
            "author": "Sam Report", "assignees": ["Jane Dev"],
            "labels": [{ "name": "backend", "color": null }, { "name": "urgent", "color": null }],
            "createdAt": "2026-01-01T00:00:00Z", "updatedAt": "2026-01-02T00:00:00Z",
            "commentCount": 2, "statusName": "Active", "statusCategory": "in_progress",
            "issueType": "Bug",
        })
    );
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].external_id, "3");
    assert_eq!(rows[1].status_category.as_deref(), Some("todo"));
    let query = fake.requests()[0].json()["query"].clone();
    assert!(
        query
            .as_str()
            .unwrap()
            .contains("[System.AssignedTo] = @Me")
    );
}

#[tokio::test]
async fn guesses_the_category_when_the_types_states_fail_to_load() {
    let (client, _, _) = setup(vec![
        (
            BATCH,
            json!({ "value": [{ "id": 1, "fields": fields(json!({ "System.State": "Closed" })) }] }),
        ),
        (BUG_STATES, json!({ "status": 500 })),
    ]);
    let rows = client.work_items(&[1]).await.unwrap();
    assert_eq!(rows[0].status_category.as_deref(), Some("done"));
    assert_eq!(rows[0].state, "closed");
}

#[tokio::test]
async fn escapes_quotes_in_a_title_search() {
    let (client, fake, _) = setup(vec![("POST /_apis/wit/wiql", json!({ "workItems": [] }))]);
    assert!(client.search_title("it's broken").await.unwrap().is_empty());
    let query = fake.requests()[0].json()["query"].clone();
    assert!(
        query
            .as_str()
            .unwrap()
            .contains("[System.Title] CONTAINS 'it''s broken'")
    );
}

#[tokio::test]
async fn loads_detail_with_markdown_comments_and_states() {
    let item = json!({ "id": 7, "fields": fields(json!({
        "System.Description": "<div>Steps: <b>login</b></div>",
        "Microsoft.VSTS.Common.Priority": 2,
    })) });
    let (client, _, _) = setup(vec![
        (ITEM, item),
        (
            COMMENTS,
            json!({ "comments": [
            { "text": "<p>Seen it too</p>", "createdBy": { "displayName": "Ann" }, "createdDate": "d1" },
        ] }),
        ),
        (BUG_STATES, bug_states()),
    ]);
    let detail = serde_json::to_value(client.work_item_detail(7).await.unwrap()).unwrap();
    assert_eq!(detail["body"], "Steps: **login**");
    assert_eq!(
        detail["comments"],
        json!([{ "author": "Ann", "body": "Seen it too", "createdAt": "d1" }])
    );
    assert_eq!(detail["commentCount"], 1);
    assert_eq!(detail["priority"], "2");
    assert_eq!(detail["assignee"], "Jane Dev");
    assert_eq!(detail["statusCategory"], "in_progress");
    assert_eq!(detail["bodyField"], "description");
    let names: Vec<_> = detail["states"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| &s["name"])
        .collect();
    assert_eq!(names, ["New", "Active", "Resolved", "Closed"]);
}

#[tokio::test]
async fn asks_for_relations_and_lists_linked_items_with_their_titles() {
    let org = next_org();
    let link = |id: i64, name: &str| json!({ "url": format!("{org}/_apis/wit/workItems/{id}"), "attributes": { "name": name } });
    let item = json!({ "id": 7, "fields": fields(json!({})), "relations": [
        link(3, "Predecessor"),
        link(1, "Parent"),
        // A commit link isn't a work item.
        { "rel": "ArtifactLink", "url": "vstfs:///Git/Commit/abc", "attributes": { "name": "Fixed in Commit" } },
    ] });
    let fake = routes(
        &org,
        vec![
            (ITEM, item),
            (COMMENTS, json!({ "comments": [] })),
            (BUG_STATES, bug_states()),
            (
                BATCH,
                json!({ "value": [
            { "id": 1, "fields": fields(json!({ "System.Title": "Auth epic", "System.State": "Active" })) },
            { "id": 3, "fields": fields(json!({ "System.Title": "Ship tokens", "System.State": "New" })) },
        ] }),
            ),
        ],
    );
    let detail = client(&org, fake.clone())
        .work_item_detail(7)
        .await
        .unwrap();
    assert!(fake.requests()[0].url.contains("$expand=relations"));
    let linked = |id: i64, relation: &str, title: &str, state: &str| {
        json!({ "id": id, "relation": relation, "title": title, "state": state, "type": "Bug",
            "url": format!("{org}/Web%20App/_workitems/edit/{id}") })
    };
    assert_eq!(
        serde_json::to_value(detail.relations).unwrap(),
        json!([
            linked(3, "Predecessor", "Ship tokens", "New"),
            linked(1, "Parent", "Auth epic", "Active"),
        ])
    );
}

#[tokio::test]
async fn still_lists_links_when_the_linked_items_cant_be_loaded() {
    let org = next_org();
    let item = json!({ "id": 7, "fields": fields(json!({})), "relations": [
        { "url": format!("{org}/_apis/wit/workItems/3"), "attributes": { "name": "Successor" } },
    ] });
    let fake = routes(
        &org,
        vec![
            (ITEM, item),
            (COMMENTS, json!({ "comments": [] })),
            (BUG_STATES, bug_states()),
            (BATCH, json!({ "status": 500 })),
        ],
    );
    let detail = client(&org, fake).work_item_detail(7).await.unwrap();
    assert_eq!(
        serde_json::to_value(detail.relations).unwrap(),
        json!([{ "id": 3, "relation": "Successor", "title": "", "state": "", "type": "", "url": "" }])
    );
}

#[tokio::test]
async fn falls_back_to_repro_steps_when_a_bug_has_no_description() {
    let item = json!({ "id": 7, "fields": fields(json!({
        "Microsoft.VSTS.TCM.ReproSteps": "<div>Click login</div>",
    })) });
    let (client, _, _) = setup(vec![
        (ITEM, item),
        (COMMENTS, json!({ "comments": [] })),
        (BUG_STATES, bug_states()),
    ]);
    let detail = client.work_item_detail(7).await.unwrap();
    assert_eq!(detail.detail.body, "Click login");
    assert_eq!(detail.body_field, BoardsBodyField::ReproSteps);
}

#[tokio::test]
async fn skips_items_the_batch_omits_because_they_were_deleted() {
    let (client, _, _) = setup(vec![
        (
            BATCH,
            json!({ "value": [null, { "id": 2, "fields": fields(json!({})) }] }),
        ),
        (BUG_STATES, bug_states()),
    ]);
    let rows = client.work_items(&[1, 2]).await.unwrap();
    let ids: Vec<_> = rows.iter().map(|r| r.external_id.as_str()).collect();
    assert_eq!(ids, ["2"]);
}

#[tokio::test]
async fn splits_a_long_id_list_into_batches() {
    let (client, fake, _) = setup(vec![(BATCH, json!({ "value": [] }))]);
    let ids: Vec<i64> = (1..=201).chain([1]).collect();
    client.work_items(&ids).await.unwrap();
    let sizes: Vec<_> = fake
        .requests()
        .iter()
        .map(|r| r.json()["ids"].as_array().unwrap().len())
        .collect();
    assert_eq!(sizes, [200, 1]);
    // Without this, one deleted item fails the whole batch.
    assert_eq!(fake.requests()[0].json()["errorPolicy"], "omit");
}

#[tokio::test]
async fn lists_the_types_a_project_files_leaving_out_hidden_and_disabled_ones() {
    let (client, _, _) = setup(vec![
        (
            "/Web%20App/_apis/wit/workitemtypes",
            json!({ "value": [
            { "name": "Bug" }, { "name": "Task" }, { "name": "Shared Steps" },
            { "name": "Epic", "isDisabled": true },
        ] }),
        ),
        (
            "/Web%20App/_apis/wit/workitemtypecategories",
            json!({ "value": [
            { "referenceName": "Microsoft.BugCategory", "workItemTypes": [{ "name": "Bug" }] },
            { "referenceName": "Microsoft.HiddenCategory", "workItemTypes": [{ "name": "Shared Steps" }] },
        ] }),
        ),
    ]);
    assert_eq!(
        client.work_item_types("Web App").await.unwrap(),
        ["Bug", "Task"]
    );
}

fn add_op(field: &str, value: &str) -> Value {
    json!({ "op": "add", "path": format!("/fields/{field}"), "value": value })
}

#[tokio::test]
async fn puts_a_non_bugs_text_in_description_and_leaves_out_fields_not_given() {
    let (client, fake, _) = setup(vec![
        (
            "POST /Web/_apis/wit/workitems/$User%20Story",
            json!({ "id": 13, "fields": fields(json!({ "System.WorkItemType": "User Story" })) }),
        ),
        (
            "/Web%20App/_apis/wit/workitemtypes/User%20Story/states",
            bug_states(),
        ),
    ]);
    let input = NewWorkItem {
        title: "Story".into(),
        description: Some("Why".into()),
        ..Default::default()
    };
    client
        .create_work_item("Web", "User Story", &input)
        .await
        .unwrap();
    assert_eq!(
        fake.requests()[0].json(),
        json!([
            add_op("System.Title", "Story"),
            add_op("System.Description", "<div>Why</div>"),
        ])
    );
}

#[tokio::test]
async fn creates_with_a_json_patch_putting_a_bugs_text_in_repro_steps() {
    let (client, fake, _) = setup(vec![
        (
            "POST /Web%20App/_apis/wit/workitems/$Bug",
            json!({ "id": 12, "fields": fields(json!({})) }),
        ),
        (BUG_STATES, bug_states()),
    ]);
    let input = NewWorkItem {
        title: "Fix the login bug".into(),
        description: Some("Click login".into()),
        area_path: Some("Web App\\Auth".into()),
        tags: vec!["backend".into(), "urgent".into()],
        parent: None,
    };
    let created = client
        .create_work_item("Web App", "Bug", &input)
        .await
        .unwrap();
    assert_eq!(created.external_id, "12");
    assert_eq!(created.status_name.as_deref(), Some("Active"));
    let request = &fake.requests()[0];
    assert_eq!(content_type(request), "application/json-patch+json");
    assert_eq!(
        request.json(),
        json!([
            add_op("System.Title", "Fix the login bug"),
            add_op("Microsoft.VSTS.TCM.ReproSteps", "<div>Click login</div>"),
            add_op("System.AreaPath", "Web App\\Auth"),
            add_op("System.Tags", "backend; urgent"),
        ])
    );
}

fn patching() -> (AzureBoardsClient, Arc<Fake>, String) {
    setup(vec![("PATCH /_apis/wit/workitems/7", json!({ "id": 7 }))])
}

#[tokio::test]
async fn sends_a_state_change_in_the_same_patch_as_the_fields() {
    let (client, fake, _) = patching();
    let update = BoardsFieldUpdate {
        title: Some("Renamed".into()),
        state: Some("Closed".into()),
        ..Default::default()
    };
    client.update_fields(7, &update).await.unwrap();
    assert_eq!(fake.count(), 1);
    assert_eq!(
        fake.requests()[0].json(),
        json!([
            add_op("System.State", "Closed"),
            add_op("System.Title", "Renamed")
        ])
    );
}

#[tokio::test]
async fn writes_repro_steps_when_that_is_the_field_being_edited() {
    let (client, fake, _) = patching();
    let update = BoardsFieldUpdate {
        repro_steps: Some("Click login".into()),
        ..Default::default()
    };
    client.update_fields(7, &update).await.unwrap();
    assert_eq!(
        fake.requests()[0].json(),
        json!([add_op(
            "Microsoft.VSTS.TCM.ReproSteps",
            "<div>Click login</div>"
        )])
    );
}

#[tokio::test]
async fn sends_field_edits_as_a_json_patch_document() {
    let (client, fake, _) = patching();
    let update = BoardsFieldUpdate {
        title: Some("New title".into()),
        description: Some("a < b".into()),
        tags: Some(vec!["x".into(), "y".into()]),
        ..Default::default()
    };
    client.update_fields(7, &update).await.unwrap();
    let request = &fake.requests()[0];
    assert_eq!(request.method, Method::PATCH);
    assert_eq!(content_type(request), "application/json-patch+json");
    assert_eq!(
        request.json(),
        json!([
            add_op("System.Title", "New title"),
            add_op("System.Description", "<div>a &lt; b</div>"),
            add_op("System.Tags", "x; y"),
        ])
    );
}

#[tokio::test]
async fn clears_the_assignee_with_a_remove_op() {
    let (client, fake, _) = patching();
    client.assign(7, None).await.unwrap();
    assert_eq!(
        fake.requests()[0].json(),
        json!([{ "op": "remove", "path": "/fields/System.AssignedTo" }])
    );
}

#[tokio::test]
async fn posts_a_comment_to_the_items_project() {
    let (client, fake, _) = setup(vec![
        (
            ITEM,
            json!({ "id": 7, "fields": { "System.TeamProject": "Web App" } }),
        ),
        (
            "POST /Web%20App/_apis/wit/workItems/7/comments",
            json!({ "text": "<div>hi</div>", "createdBy": { "displayName": "Me" }, "createdDate": "d2" }),
        ),
    ]);
    let comment = client.add_comment(7, "hi").await.unwrap();
    assert_eq!(
        serde_json::to_value(comment).unwrap(),
        json!({ "author": "Me", "body": "hi", "createdAt": "d2" })
    );
    let post = &fake.requests()[1];
    assert_eq!(post.method, Method::POST);
    assert!(post.url.contains("api-version=7.1-preview.4"));
    assert_eq!(post.json(), json!({ "text": "<div>hi</div>" }));
}

#[tokio::test]
async fn includes_azures_error_message_when_a_request_fails() {
    let (client, _, _) = setup(vec![(
        "PATCH /_apis/wit/workitems/7",
        json!({ "status": 400 }),
    )]);
    let error = client.set_state(7, "Nope").await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "azure boards PATCH /_apis/wit/workitems/7 -> 400: nope"
    );
}

#[tokio::test]
async fn reads_an_items_state_and_its_types_states() {
    let (client, _, _) = setup(vec![
        (ITEM, json!({ "id": 7, "fields": fields(json!({})) })),
        (BUG_STATES, bug_states()),
    ]);
    let info = client.state_info(7).await.unwrap();
    assert_eq!(info.state, "Active");
    assert_eq!(info.states.len(), 4);
}

#[tokio::test]
async fn prefers_the_account_email_as_the_unique_name() {
    let (client, _, _) = setup(vec![(
        "/_apis/connectionData",
        json!({ "authenticatedUser": {
        "id": "u1", "providerDisplayName": "Jane Dev",
        "properties": { "Account": { "$value": "jane@acme.com" } },
    } }),
    )]);
    let viewer = client.viewer().await.unwrap();
    assert_eq!(
        (viewer.login.as_str(), viewer.unique_name.as_str()),
        ("Jane Dev", "jane@acme.com")
    );
}

#[tokio::test]
async fn asks_for_the_viewer_once_per_org_and_token() {
    let org = next_org();
    let fake = routes(
        &org,
        vec![(
            "/_apis/connectionData",
            json!({ "authenticatedUser": { "id": "u1", "providerDisplayName": "Jane" } }),
        )],
    );
    for token in ["pat", "pat", "other"] {
        AzureBoardsClient::with_transport(token, &org, fake.clone())
            .unwrap()
            .viewer()
            .await
            .unwrap();
    }
    assert_eq!(fake.count(), 2);
}

#[test]
fn builds_a_client_only_for_an_azure_org_url() {
    let build = |url| boards_client_from_config(Some("pat"), url);
    assert!(build(Some("https://dev.azure.com/acme")).is_some());
    assert!(build(Some("https://evil.example.com")).is_none());
    assert!(build(None).is_none());
}

#[tokio::test]
async fn sends_the_pat_with_an_empty_user_and_no_request_for_no_changes() {
    let (client, fake, _) = patching();
    client
        .update_fields(7, &BoardsFieldUpdate::default())
        .await
        .unwrap();
    assert_eq!(fake.count(), 0);
    client.set_state(7, "Closed").await.unwrap();
    // base64(":pat")
    assert_eq!(
        fake.requests()[0].headers["authorization"],
        "Basic OnBhdA=="
    );
}

#[tokio::test]
async fn rejects_an_empty_answer_to_a_read_but_not_to_a_patch() {
    let (client, _, _) = setup(vec![
        ("POST /_apis/wit/wiql", Value::Null),
        (ITEM, Value::Null),
    ]);
    assert!(client.assigned_to_me().await.is_err());
    assert!(client.add_comment(7, "hi").await.is_err());
    client.set_state(7, "Closed").await.unwrap();
}

#[tokio::test]
async fn fails_a_create_that_returns_no_item() {
    let (client, _, _) = setup(vec![("POST /Web/_apis/wit/workitems/$Task", json!({}))]);
    let input = NewWorkItem {
        title: "x".into(),
        ..Default::default()
    };
    assert!(
        client
            .create_work_item("Web", "Task", &input)
            .await
            .is_err()
    );
}
