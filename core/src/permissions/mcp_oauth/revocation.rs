//! Asks the provider to take back the old access of an ended sign-in.

use axum::http::StatusCode;

use super::ending::Revoked;
use super::ssrf::{DnsResolver, check_oauth_endpoint, pinned_client};
use super::store::GrantRecord;

/// One request (RFC 7009) as the client that got the tokens: for the refresh token, because a provider ends the access
/// tokens with it, and for the access token if there is no other. Nothing the provider says is kept or logged but its
/// status. `held` says whether the core still holds the tokens; it is asked last, because the lookup before the request
/// takes time.
pub(super) async fn ask(
    record: &GrantRecord,
    resolver: &dyn DnsResolver,
    held: impl Fn() -> bool,
) -> Revoked {
    let Some(endpoint) = record.revocation_endpoint.as_deref() else {
        return Revoked::Refused;
    };
    let Ok(target) = check_oauth_endpoint(&record.upstream_url, endpoint, resolver).await else {
        return Revoked::Failed;
    };
    let Ok(client) = pinned_client(&target) else {
        return Revoked::Failed;
    };
    let tokens = &record.tokens;
    let (token, kind) = match tokens.refresh_token.as_deref() {
        Some(token) if !token.is_empty() => (token, "refresh_token"),
        _ => (tokens.access_token.as_str(), "access_token"),
    };
    let mut form = vec![("token", token), ("token_type_hint", kind)];
    form.extend(record.client_id.as_deref().map(|id| ("client_id", id)));
    let secret = record.client_secret.as_deref();
    form.extend(secret.map(|secret| ("client_secret", secret)));
    if !held() {
        return Revoked::Failed;
    }
    // The error of a request names its address, so it is not logged.
    let Ok(reply) = client.post(target.url).form(&form).send().await else {
        return Revoked::Failed;
    };
    let status = reply.status();
    if status.is_success() {
        return Revoked::Taken;
    }
    eprintln!(
        "lina-core: the provider answered the revocation of the ended MCP sign-in {} with {status}",
        record.grant_id
    );
    match status {
        StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            Revoked::Refused
        }
        _ => Revoked::Failed,
    }
}
