// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Which source the Apple apps start with. Invented data is only ever an explicit choice.

use std::env;

use lina_native_client::{Api, Cache, ClientName, ServerUrl, Timing, Token};

use crate::{
    live::LiveSource,
    source::{ConversationSource, NoSource},
    synthetic::SyntheticSource,
};

/// `--server <address>` follows that core with the device token in `LINA_TOKEN`, which stays off the
/// command line because other users of the machine can read that. `--synthetic` shows invented data.
pub fn source_from_environment(client: ClientName) -> Box<dyn ConversationSource> {
    choose(env::args().skip(1), env::var("LINA_TOKEN").ok(), client)
}

fn choose(
    mut arguments: impl Iterator<Item = String>,
    token: Option<String>,
    client: ClientName,
) -> Box<dyn ConversationSource> {
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--synthetic" => return Box::new(SyntheticSource::default()),
            "--server" => {
                return match live(arguments.next(), token, client) {
                    Ok(source) => Box::new(source),
                    Err(problem) => Box::new(NoSource(problem.into())),
                };
            }
            _ => {}
        }
    }
    Box::new(NoSource("연결할 LINA 서버가 정해지지 않았습니다.".into()))
}

fn live(server: Option<String>, token: Option<String>, client: ClientName) -> Result<LiveSource, &'static str> {
    let server = server.and_then(|server| ServerUrl::parse(&server).ok());
    let server = server.ok_or("LINA 서버 주소가 올바르지 않습니다.")?;
    let token = token.and_then(|token| Token::new(&token).ok());
    let token = token.ok_or("이 기기의 LINA 토큰이 없습니다.")?;
    let cache = env::home_dir().map(|home| {
        let folder = home.join("Library/Caches/system.lina.proto");
        Cache::new(folder.join("display.json"), &server)
    });
    let api = Api::new(server, client, token).map_err(|_| "이 기기에서 보안 연결을 준비하지 못했습니다.")?;
    LiveSource::start(api, cache, Timing::default()).map_err(|_| "연결에 필요한 스레드를 만들지 못했습니다.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invented_data_is_shown_only_when_it_is_asked_for() {
        let start = |arguments: &[&str]| {
            let arguments: Vec<_> = arguments.iter().map(|&argument| argument.to_owned()).collect();
            choose(arguments.into_iter(), None, ClientName::Desktop)
        };
        let synthetic = start(&["--conversation", "garden", "--synthetic"]);
        assert!(synthetic.notice().is_none() && !synthetic.conversations().is_empty());
        for arguments in [&[][..], &["--server", "nowhere"], &["--server", "http://127.0.0.1:1"]] {
            let source = start(arguments);
            assert!(source.conversations().is_empty(), "{arguments:?}");
            assert!(source.notice().is_some(), "{arguments:?}");
        }
    }
}
