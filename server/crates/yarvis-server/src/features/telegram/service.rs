//! Which Yarvis chat session each Telegram chat is talking to, and the
//! provider and model it replies with. The row survives restarts, so a
//! conversation picks up where it left off.
//! Ported from `sidecar/src/telegram/service.ts`.

use sqlx::PgPool;
use uuid::Uuid;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct TelegramChatState {
    pub chat_id: i64,
    pub active_session_id: Option<Uuid>,
    pub provider: Option<String>,
    pub model: Option<String>,
}

pub async fn get_chat_state(db: &PgPool, chat_id: i64) -> sqlx::Result<Option<TelegramChatState>> {
    sqlx::query_as(
        "SELECT chat_id, active_session_id, provider, model FROM telegram_chats WHERE chat_id = $1",
    )
    .bind(chat_id)
    .fetch_optional(db)
    .await
}

/// Points a chat at a session, adding its row on first contact.
pub async fn set_active_session(db: &PgPool, chat_id: i64, session_id: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO telegram_chats (chat_id, active_session_id) VALUES ($1, $2)
         ON CONFLICT (chat_id) DO UPDATE SET active_session_id = $2, updated_at = now()",
    )
    .bind(chat_id)
    .bind(session_id)
    .execute(db)
    .await
    .map(drop)
}

/// Sets the provider and model a chat replies with (`/setmodel`).
pub async fn set_provider_model(
    db: &PgPool,
    chat_id: i64,
    provider: &str,
    model: &str,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO telegram_chats (chat_id, provider, model) VALUES ($1, $2, $3)
         ON CONFLICT (chat_id) DO UPDATE SET provider = $2, model = $3, updated_at = now()",
    )
    .bind(chat_id)
    .bind(provider)
    .bind(model)
    .execute(db)
    .await
    .map(drop)
}
