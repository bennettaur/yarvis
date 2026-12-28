//! `/api/sidecar/api/wip`.

use axum::body::Bytes;
use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;

use super::config::{WipConfig, WipSources, get_wip_config, save_wip_config};
use super::service::{WipItem, WipOverview, get_wip_overview};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::{QueryPairs, json_body};

const MAX_LABELS: usize = 50;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_route))
        .route("/overview", get(overview_route))
        .route("/config", get(config_route).put(save_route))
}

/// Every item in a row of its own, for clients that predate `/overview` and
/// would never show what is under `related`.
async fn list_route(State(state): State<AppState>) -> ApiResult<Json<Vec<WipItem>>> {
    let items = get_wip_overview(&state, false).await?.items;
    let rows = items.into_iter().flat_map(|mut item| {
        let related = std::mem::take(&mut item.related);
        std::iter::once(item).chain(related)
    });
    Ok(Json(rows.collect()))
}

/// `?refresh=true` is the user asking for the list again, so no held answer
/// will do.
async fn overview_route(
    State(state): State<AppState>,
    query: QueryPairs,
) -> ApiResult<Json<WipOverview>> {
    let refresh = query.get("refresh") == Some("true");
    Ok(Json(get_wip_overview(&state, refresh).await?))
}

async fn config_route(State(state): State<AppState>) -> ApiResult<Json<WipConfig>> {
    state.db.pool()?;
    get_wip_config(&state.settings)
        .await
        .map(Json)
        .map_err(ApiError::internal)
}

/// A save names every source, unlike a stored section, which may predate one.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveBody {
    sources: SaveSources,
    issue_labels: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveSources {
    my_prs: bool,
    starred_prs: bool,
    reviews: bool,
    issues: bool,
    tasks: bool,
    workspaces: bool,
}

async fn save_route(State(state): State<AppState>, body: Bytes) -> ApiResult<Json<WipConfig>> {
    state.db.pool()?;
    let body: SaveBody = json_body(&body)?;
    if body.issue_labels.len() > MAX_LABELS {
        return Err(ApiError::bad_request(format!(
            "issueLabels: at most {MAX_LABELS}"
        )));
    }
    // A blank label would widen the label query to every issue.
    let issue_labels = body
        .issue_labels
        .iter()
        .map(|label| {
            Some(label.trim())
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .ok_or_else(|| ApiError::bad_request("issueLabels: a label can't be blank"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let s = body.sources;
    let input = WipConfig {
        sources: WipSources {
            my_prs: s.my_prs,
            starred_prs: s.starred_prs,
            reviews: s.reviews,
            issues: s.issues,
            tasks: s.tasks,
            workspaces: s.workspaces,
        },
        issue_labels,
    };
    save_wip_config(&state.settings, input)
        .await
        .map(Json)
        .map_err(ApiError::internal)
}
