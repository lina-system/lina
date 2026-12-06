//! The environment a command starts with: the core's own, less every credential the core or a provider holds, with a
//! PATH that finds the usual tools.

use std::collections::HashSet;
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

/// Where the usual tools live on Linux and macOS, added after the PATH's own entries when missing.
const SANE_PATH: [&str; 8] = [
    "/opt/homebrew/bin",
    "/opt/homebrew/sbin",
    "/usr/local/sbin",
    "/usr/local/bin",
    "/usr/sbin",
    "/usr/bin",
    "/sbin",
    "/bin",
];

/// The names a command never sees, compared upper-cased: the provider, tool and gateway credentials of the Python
/// reference, the core's own credentials, and the supervisor's handles. In name order, so a new name has its own place.
const BLOCKED: &[&str] = &[
    "ACTUAL_API_KEY",
    "ACTUAL_BASE_URL",
    "AI_GATEWAY_API_KEY",
    "AI_GATEWAY_BASE_URL",
    "ALIBABA_CODING_PLAN_API_KEY",
    "ALIBABA_CODING_PLAN_BASE_URL",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_TOKEN",
    "API_SERVER_ENABLED",
    "API_SERVER_HOST",
    "API_SERVER_KEY",
    "API_SERVER_MODEL_NAME",
    "API_SERVER_PORT",
    "ARCEEAI_API_KEY",
    "ARCEE_BASE_URL",
    "BRAVE_SEARCH_API_KEY",
    "BROWSERBASE_API_KEY",
    "BROWSERBASE_PROJECT_ID",
    "BROWSER_USE_API_KEY",
    "BRV_API_KEY",
    "CAMOFOX_API_KEY",
    "CAMOFOX_URL",
    "COHERE_API_KEY",
    "CONNECTOR_GATEWAY_URL",
    "COPILOT_ACP_BASE_URL",
    "COPILOT_API_BASE_URL",
    "COPILOT_GITHUB_TOKEN",
    "DASHSCOPE_API_KEY",
    "DASHSCOPE_BASE_URL",
    "DAYTONA_API_KEY",
    "DEEPSEEK_API_KEY",
    "DEEPSEEK_BASE_URL",
    "DISCORD_AUTO_THREAD",
    "DISCORD_FREE_RESPONSE_CHANNELS",
    "DISCORD_HOME_CHANNEL",
    "DISCORD_HOME_CHANNEL_NAME",
    "DISCORD_REQUIRE_MENTION",
    "ELEVENLABS_API_KEY",
    "EMAIL_ADDRESS",
    "EMAIL_HOME_ADDRESS",
    "EMAIL_HOME_ADDRESS_NAME",
    "EMAIL_IMAP_HOST",
    "EMAIL_PASSWORD",
    "EMAIL_SMTP_HOST",
    "EXA_API_KEY",
    "FAL_KEY",
    "FEISHU_ENCRYPT_KEY",
    "FEISHU_VERIFICATION_TOKEN",
    "FIRECRAWL_API_KEY",
    "FIRECRAWL_API_URL",
    "FIRECRAWL_BROWSER_TTL",
    "FIRECRAWL_GATEWAY_URL",
    "FIREWORKS_API_KEY",
    "GATEWAY_ALLOWED_USERS",
    "GATEWAY_ALLOW_ALL_USERS",
    "GATEWAY_PROXY_KEY",
    "GATEWAY_PROXY_URL",
    "GATEWAY_RELAY_DELIVERY_KEY",
    "GATEWAY_RELAY_ID",
    "GATEWAY_RELAY_SECRET",
    "GEMINI_API_KEY",
    "GEMINI_BASE_URL",
    "GH_TOKEN",
    "GITHUB_APP_ID",
    "GITHUB_APP_INSTALLATION_ID",
    "GITHUB_APP_PRIVATE_KEY_PATH",
    "GITHUB_TOKEN",
    "GLM_API_KEY",
    "GLM_BASE_URL",
    "GMI_API_KEY",
    "GMI_BASE_URL",
    "GOOGLE_API_KEY",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GROQ_API_KEY",
    "HASS_TOKEN",
    "HASS_URL",
    "HELICONE_API_KEY",
    "HERMES_ANON_API_SECRET",
    "HERMES_DASHBOARD_BASIC_AUTH_PASSWORD",
    "HERMES_DASHBOARD_BASIC_AUTH_SECRET",
    "HERMES_DASHBOARD_DRAIN_SECRET",
    "HERMES_DASHBOARD_OIDC_CLIENT_SECRET",
    "HERMES_DASHBOARD_SESSION_TOKEN",
    "HERMES_LANGFUSE_BASE_URL",
    "HERMES_LANGFUSE_PUBLIC_KEY",
    "HERMES_LANGFUSE_SECRET_KEY",
    "HERMES_MEET_REALTIME_KEY",
    "HF_BASE_URL",
    "HF_TOKEN",
    "HINDSIGHT_API_KEY",
    "HINDSIGHT_API_URL",
    "HONCHO_API_KEY",
    "HONCHO_BASE_URL",
    "KEENABLE_API_KEY",
    "KILOCODE_API_KEY",
    "KILOCODE_BASE_URL",
    "KIMI_API_KEY",
    "KIMI_BASE_URL",
    "KIMI_CN_API_KEY",
    "KIMI_CODING_API_KEY",
    "KREA_API_KEY",
    "LINA_APP_TOKEN",
    "LINA_LARGE_FILES_KEY_ID",
    "LINA_LARGE_FILES_SECRET",
    "LINA_PUSH_VAPID_PRIVATE_KEY",
    "LINA_SECRETS_TOKEN",
    "LINA_STORE_DSN",
    "LINA_STORE_OWNER_DSN",
    "LLM_MODEL",
    "MAGPIE_API_KEY",
    "MAGPIE_BASE_URL",
    "MEM0_API_KEY",
    "MINIMAX_API_KEY",
    "MINIMAX_BASE_URL",
    "MINIMAX_CN_API_KEY",
    "MINIMAX_CN_BASE_URL",
    "MISTRAL_API_KEY",
    "MODAL_TOKEN_ID",
    "MODAL_TOKEN_SECRET",
    "MSGRAPH_CLIENT_SECRET",
    "MSGRAPH_WEBHOOK_CLIENT_STATE",
    "NOTIFY_SOCKET",
    "NOUS_API_KEY",
    "NVIDIA_API_KEY",
    "NVIDIA_BASE_URL",
    "OLLAMA_API_KEY",
    "OLLAMA_BASE_URL",
    "OPENAI_API_BASE",
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "OPENAI_ORGANIZATION",
    "OPENAI_ORG_ID",
    "OPENCODE_GO_API_KEY",
    "OPENCODE_GO_BASE_URL",
    "OPENCODE_ZEN_API_KEY",
    "OPENCODE_ZEN_BASE_URL",
    "OPENROUTER_API_KEY",
    "OPENVIKING_API_KEY",
    "OPENVIKING_ENDPOINT",
    "OP_CONNECT_HOST",
    "OP_CONNECT_TOKEN",
    "OP_SERVICE_ACCOUNT_TOKEN",
    "PARALLEL_API_KEY",
    "PERPLEXITY_API_KEY",
    "PORCUPINE_ACCESS_KEY",
    "QQ_STT_API_KEY",
    "QWEN_API_KEY",
    "RETAINDB_API_KEY",
    "RETAINDB_BASE_URL",
    "SEARXNG_URL",
    "SIGNAL_ACCOUNT",
    "SIGNAL_ALLOWED_USERS",
    "SIGNAL_GROUP_ALLOWED_USERS",
    "SIGNAL_HOME_CHANNEL",
    "SIGNAL_HOME_CHANNEL_NAME",
    "SIGNAL_HTTP_URL",
    "SIGNAL_IGNORE_STORIES",
    "SLACK_ALLOWED_USERS",
    "SLACK_HOME_CHANNEL",
    "SLACK_HOME_CHANNEL_NAME",
    "STEPFUN_API_KEY",
    "STEPFUN_BASE_URL",
    "SUDO_PASSWORD",
    "SUPERMEMORY_API_KEY",
    "TAVILY_API_KEY",
    "TELEGRAM_ALLOWED_USERS",
    "TELEGRAM_ALLOW_ALL_USERS",
    "TELEGRAM_BOT_TOKEN",
    "TELEGRAM_HOME_CHANNEL",
    "TELEGRAM_HOME_CHANNEL_NAME",
    "TELEGRAM_PROXY",
    "TELEGRAM_WEBHOOK_SECRET",
    "TOGETHER_API_KEY",
    "TOKENHUB_API_KEY",
    "TOKENHUB_BASE_URL",
    "TOOL_GATEWAY_DOMAIN",
    "TOOL_GATEWAY_SCHEME",
    "TOOL_GATEWAY_URL",
    "TOOL_GATEWAY_USER_TOKEN",
    "VERCEL_OIDC_TOKEN",
    "VERCEL_PROJECT_ID",
    "VERCEL_TEAM_ID",
    "VERCEL_TOKEN",
    "VOICE_TOOLS_OPENAI_KEY",
    "WATCHDOG_PID",
    "WATCHDOG_USEC",
    "WEBHOOK_ENABLED",
    "WEBHOOK_PORT",
    "WEBHOOK_SECRET",
    "WHATSAPP_ALLOWED_USERS",
    "WHATSAPP_ENABLED",
    "WHATSAPP_MODE",
    "XAI_API_KEY",
    "XAI_BASE_URL",
    "XIAOMI_API_KEY",
    "XIAOMI_BASE_URL",
    "YUANBAO_APP_KEY",
    "ZAI_API_KEY",
    "Z_AI_API_KEY",
];

/// `vars` without the blocked names, and with PATH completed.
pub fn scrubbed(vars: impl IntoIterator<Item = (OsString, OsString)>) -> Vec<(OsString, OsString)> {
    let mut path = None;
    let mut kept: Vec<(OsString, OsString)> = vars
        .into_iter()
        .filter(|(name, _)| !blocked(name))
        .filter_map(|(name, value)| {
            if name == "PATH" {
                path = Some(value);
                return None;
            }
            Some((name, value))
        })
        .collect();
    kept.push((
        "PATH".into(),
        completed(path.as_deref().map(OsStrExt::as_bytes)),
    ));
    kept
}

fn blocked(name: &OsString) -> bool {
    // A name that is not UTF-8 is no name the lists hold.
    let Some(name) = name.to_str() else {
        return false;
    };
    let upper = name.to_uppercase();
    BLOCKED.contains(&upper.as_str())
        || (upper.starts_with("AUXILIARY_")
            && (upper.ends_with("_API_KEY") || upper.ends_with("_BASE_URL")))
        || (upper.starts_with("GATEWAY_RELAY_")
            && ["_SECRET", "_KEY", "_TOKEN"]
                .iter()
                .any(|end| upper.ends_with(end)))
        || name.starts_with("_HERMES_FORCE_")
}

/// bash on the core's own PATH, completed. A conversation's PATH is not asked: a command may export one without bash,
/// and its next command must still start. The bare name when there is none, so the spawn fails and says why.
pub fn bash() -> PathBuf {
    let path = completed(std::env::var_os("PATH").as_deref().map(OsStrExt::as_bytes));
    std::env::split_paths(&path)
        .map(|folder| folder.join("bash"))
        .find(|bash| bash.is_file())
        .unwrap_or_else(|| PathBuf::from("bash"))
}

/// The PATH's own entries in order, empty and repeated ones dropped, then the missing usual ones, then ~/.local/bin
/// when it is a folder.
fn completed(path: Option<&[u8]>) -> OsString {
    let local = std::env::home_dir()
        .map(|home| home.join(".local/bin"))
        .filter(|local| local.is_dir())
        .map(|local| local.into_os_string().into_vec());
    let mut seen = HashSet::new();
    let entries: Vec<&[u8]> = path
        .unwrap_or_default()
        .split(|byte| *byte == b':')
        .chain(SANE_PATH.iter().map(|entry| entry.as_bytes()))
        .chain(local.as_deref())
        .filter(|entry| !entry.is_empty() && seen.insert(*entry))
        .collect();
    OsString::from_vec(entries.join(&b':'))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::scrubbed;

    #[test]
    fn a_command_sees_neither_the_secrets_token_nor_the_backends_own() {
        let names = [
            "HOME",
            "LINA_SECRETS_TOKEN",
            "OP_CONNECT_HOST",
            "OP_CONNECT_TOKEN",
            "OP_SERVICE_ACCOUNT_TOKEN",
            "op_service_account_token",
        ];
        let vars = names.map(|name| (OsString::from(name), OsString::from("value")));
        let kept: Vec<OsString> = scrubbed(vars).into_iter().map(|(name, _)| name).collect();
        assert_eq!(kept, ["HOME", "PATH"]);
    }
}
