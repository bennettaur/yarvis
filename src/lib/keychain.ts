import { core } from "./core";

/** Secrets the app manages, mirrored from the Rust `SECRET_KEYS` allowlist.
 * Non-sensitive configuration that used to ride alongside these (org URLs, an
 * account email) now lives in `lib/settings` instead — except the Telegram
 * chat-id allowlist, which stays here: with OTP off by default it's the bot's
 * only access-control check, so it keeps the Keychain's authorization gate
 * rather than becoming a plain, freely-editable setting. */
export type SecretKey =
  | "anthropic_api_key"
  | "gemini_api_key"
  | "cerebras_api_key"
  | "huggingface_api_key"
  | "github_token"
  | "azure_devops_token"
  | "jira_api_token"
  | "google_client_secret"
  | "parallel_api_key"
  | "verify_agent_signing_key"
  | "factory_github_app_private_key"
  | "factory_anthropic_api_key"
  | "factory_claude_oauth_token"
  // Telegram remote control. These are managed by the dedicated TelegramSection
  // rather than the generic Secrets list, so they are intentionally absent from
  // the SECRETS array below.
  | "telegram_bot_token"
  | "telegram_allowed_chat_ids"
  | "telegram_otp_secret";

export interface SecretMeta {
  key: SecretKey;
  label: string;
  placeholder: string;
  help: string;
}

export const SECRETS: SecretMeta[] = [
  {
    key: "anthropic_api_key",
    label: "Anthropic API key",
    placeholder: "sk-ant-...",
    help: "Anthropic Console key for Claude chat and Agent SDK delegation.",
  },
  {
    key: "gemini_api_key",
    label: "Gemini API key",
    placeholder: "AIza...",
    help: "Google Gemini API key for chat and embeddings.",
  },
  {
    key: "cerebras_api_key",
    label: "Cerebras API key",
    placeholder: "csk-...",
    help: "Cerebras Cloud key for chat. The endpoint is fixed; no base URL to set.",
  },
  {
    key: "huggingface_api_key",
    label: "Hugging Face token",
    placeholder: "hf_...",
    help: "Hugging Face Inference token for the Voice tab's speech-to-text and text-to-speech.",
  },
  {
    key: "github_token",
    label: "GitHub token",
    placeholder: "ghp_...",
    help: "Sign in with GitHub, or paste a token: classic with repo and read:org, or fine-grained with access to your repos. Used for PRs, issues and stacks.",
  },
  {
    key: "azure_devops_token",
    label: "Azure DevOps token",
    placeholder: "Azure DevOps PAT",
    help: "Personal access token with Code (read) and Pull Request Threads (read & write) scopes.",
  },
  {
    key: "jira_api_token",
    label: "JIRA API token",
    placeholder: "Atlassian API token",
    help: "Create at id.atlassian.com under Security → API tokens.",
  },
  {
    key: "google_client_secret",
    label: "Google client secret",
    placeholder: "GOCSPX-...",
    help: "OAuth client secret paired with the Google client id, set below under Settings.",
  },
  {
    key: "parallel_api_key",
    label: "Parallel API key",
    placeholder: "Parallel API key",
    help: "Lets the assistant and the deep-researcher specialist search the web through parallel.ai. Create one at platform.parallel.ai. Searches are billed to that account.",
  },
  {
    key: "verify_agent_signing_key",
    label: "Merge reviewer signing key",
    placeholder: "One line of base64",
    help: "Signs the merge reviewer's approvals so a repo's verification gate can trust them. Make one with `bun run verify:agent-key` in the Yarvis repo.",
  },
  {
    key: "factory_github_app_private_key",
    label: "Factory GitHub App private key",
    placeholder: "-----BEGIN RSA PRIVATE KEY-----...",
    help: "The private key (.pem) of the GitHub App the factory builds as, on repos set to use it. Paste the whole file. The app's client ID goes in Settings → Credentials → Factory GitHub App client ID. Stored as factory_github_app_private_key.",
  },
  {
    key: "factory_anthropic_api_key",
    label: "Factory container API key",
    placeholder: "sk-ant-...",
    help: "The Anthropic API key container builders' model calls are sent with, on lines whose container credential is the API key. Yarvis adds it on the way out, so the container never holds it. Use a key of its own, with a spend limit. Stored as factory_anthropic_api_key.",
  },
  {
    key: "factory_claude_oauth_token",
    label: "Factory container Claude token",
    placeholder: "sk-ant-oat01-...",
    help: "A token from `claude setup-token`, for lines whose container credential is the Claude subscription. Yarvis adds it on the way out, so the container never holds it. Not yet checked against the API: if calls fail, use an API key. Stored as factory_claude_oauth_token.",
  },
];

export interface SecretStatus {
  key: string;
  present: boolean;
}

export function setSecret(key: SecretKey, value: string): Promise<void> {
  return core("set_secret", { key, value });
}

export function deleteSecret(key: SecretKey): Promise<void> {
  return core("delete_secret", { key });
}

export function listSecretStatus(): Promise<SecretStatus[]> {
  return core<SecretStatus[]>("list_secret_status");
}
