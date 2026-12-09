//! The rules that decide what a terminal command, a file read and a file write may do.
//!
//! No tool and no model live here: the tools ask, these rules answer. The write rules also hold the checked write
//! itself, so the file that was judged is the file that is written. [`rule`] answers the engine's "may I" for its own
//! tools with the same rules, on what the engine's tool reports the call touches, and [`served`] answers it for an MCP
//! server's tool by the server's trust.

pub(crate) mod command;
#[cfg(test)]
mod must_stop;
pub(crate) mod read;
pub(crate) mod write;

use std::collections::BTreeMap;
use std::fs;
use std::net::Ipv4Addr;
use std::path::Path;

use serde_json::Value;
use url::{Host, Url};

use crate::ask::Question;
use crate::redact;
use crate::skills;
use crate::wire::frame::{Ask, Tier};
use crate::wire::landlock;
use crate::wire::servers::{Access, Trust};

/// The answer to the engine's `ask` about one call of its own tools.
pub enum Rule {
    Allow,
    /// Never runs; the text says why, and the model reads it.
    Block(String),
    /// Runs only with the person's yes, asked on a card.
    Card(Question),
}

/// Where a call's paths lead: the folder the engine runs in, and the LINA home, whose credential stores no tool reads.
pub struct Roots<'a> {
    pub workdir: &'a Path,
    pub home: &'a Path,
    /// The conversation's scratch folder, the one folder a command may write to; None for a turn that has none.
    pub scratch: Option<&'a Path>,
    /// The role of the agent whose turn this is: a skill another role has is not its to read.
    pub role: &'a str,
}

/// What the person reads on the card of a command that writes outside the scratch folder.
pub const SCRATCH_ONLY: &str = "This terminal writes only in its scratch folder ($TMPDIR): this needs a run, hand it to a goal.";

/// The engine's tools that touch no file of this machine: subagents ask for each of their own calls, and waiting, a
/// list of steps and a web search reach nothing here.
const FREE: [&str; 4] = ["task", "wait", "todo", "web_search"];

/// The tag the engine puts before a folder a search reads recursively (`approvalTreeSearchKey` in the engine's
/// tools/approval-targets.ts).
const TREE: &str = "tree\0";

/// The verdict on one call of the engine's own tools. The engine's tool reports what the call touches (`tier` and
/// `targets`), resolved as it will run it, so no path syntax of the engine is read here. A tool that reports nothing
/// runs only when this table knows it touches no file.
pub fn rule(ask: &Ask, roots: &Roots) -> Rule {
    if ask.tool == "bash" {
        return match ask.arguments.get("command").and_then(Value::as_str) {
            Some(text) => command_rule(text, roots.scratch, landlock::available()),
            None => Rule::Block("bash needs the command as the string `command`.".to_owned()),
        };
    }
    if FREE.contains(&ask.tool.as_str()) {
        return Rule::Allow;
    }
    let Some(targets) = &ask.targets else {
        return Rule::Block(format!(
            "The tool {} is not available here: it did not say which files this call touches.",
            ask.tool
        ));
    };
    match ask.tier {
        Tier::Read => readable(&ask.tool, targets, roots),
        Tier::Write => writable(&ask.tool, targets, roots),
        // The engine's tools reach this tier with targets for a read that runs something: an `ssh://` address, or an
        // image inside a PDF. Nothing here needs either.
        Tier::Exec => Rule::Block(format!(
            "The tool {} is not available here for a call that runs a program on a file.",
            ask.tool
        )),
    }
}

/// The longest arguments in characters a card of an MCP call shows.
const SHOWN_ARGUMENTS: usize = 1_200;

/// The verdict on one call of the tool of the MCP server `server`, among the servers the turn was given. An untrusted
/// server's every call is a card, whatever the server says the tool does.
pub fn served(ask: &Ask, server: &str, given: &BTreeMap<String, Access>) -> Rule {
    let Some(access) = given.get(server) else {
        return Rule::Block(format!(
            "The tool {} is not available here: this turn was not given the MCP server '{server}'.",
            ask.tool
        ));
    };
    if access.trust == Trust::Full {
        return Rule::Allow;
    }
    let arguments = Value::Object(ask.arguments.clone()).to_string();
    let masked = redact::card(&redact::url_credentials(&arguments), &access.secrets);
    let mut shown: String = masked.chars().take(SHOWN_ARGUMENTS).collect();
    if shown.len() < masked.len() {
        shown.push_str("... [arguments truncated]");
    }
    Rule::Card(Question::Approval {
        target: redact::card(&format!("MCP server '{server}'"), &access.secrets),
        summary: format!(
            "{} on the untrusted MCP server '{server}' with {shown}",
            ask.tool
        ),
        code: None,
        data: None,
    })
}

/// The terminal's danger rules on the command exactly as sent. A card is for an act that reaches outside, costs money
/// or cannot be undone, which is what those rules ask about. A command writes only in `scratch`: where the operating
/// system holds it to that (`held`), a write elsewhere fails as it runs, so a danger that is only such a write is not
/// asked about; where it does not, a command whose text writes elsewhere is a card.
fn command_rule(text: &str, scratch: Option<&Path>, held: bool) -> Rule {
    let verdict = if held && scratch.is_some() {
        command::held_verdict(text, &[])
    } else {
        command::verdict(text, &[])
    };
    match verdict {
        command::Verdict::Refused(why) => Rule::Block(why.to_owned()),
        command::Verdict::Asks(hit) => Rule::Card(command_card(text, hit, LASTING)),
        command::Verdict::Runs => match scratch {
            Some(scratch) if !held && command::leaves_scratch(text, scratch) => {
                Rule::Card(Question::Approval {
                    target: text.to_owned(),
                    summary: SCRATCH_ONLY.to_owned(),
                    code: None,
                    data: None,
                })
            }
            _ => Rule::Allow,
        },
    }
}

/// Which rules a yes to a command sent over `ssh` covers on that machine until the conversation ends.
#[derive(Clone, Copy)]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the owner's switch to the narrower grant (lina#428): set LASTING to it"
    )
)]
pub(crate) enum Lasting {
    /// Every rule: the owner's choice for now (lina#428).
    EveryRule,
    /// Only the rules that ask about a change to files; a push, a database, a service, a signal, the network or a
    /// secret asks on every call.
    FileChanges,
}

pub(crate) const LASTING: Lasting = Lasting::EveryRule;

/// The card of a command the danger rules ask about. A command whose danger the rules found only in what it sends over
/// `ssh` to one machine names that machine in `data.host`, and every rule that asks about it in `data.codes`: a yes then
/// covers those rules on that machine until the conversation ends, and the card says so.
pub(crate) fn command_card(command: &str, hit: command::Hit, lasting: Lasting) -> Question {
    let codes = command::asked_codes(command);
    let host = command::ssh_host(command).filter(|_| match lasting {
        Lasting::EveryRule => true,
        Lasting::FileChanges => codes.iter().all(|code| command::changes_files(code)),
    });
    match host {
        Some(host) => Question::Approval {
            target: command.to_owned(),
            // A yes grants every rule in `codes`, so the card names each of them.
            summary: format!(
                "{} on {host}, until this conversation ends",
                codes
                    .iter()
                    .map(|code| command::why(code).unwrap_or(code))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            code: Some(hit.code),
            data: Some(
                serde_json::json!({ "host": host, "lasts": "conversation", "codes": codes }),
            ),
        },
        None => Question::Approval {
            target: command.to_owned(),
            summary: hit.why.to_owned(),
            code: Some(hit.code),
            data: None,
        },
    }
}

/// The keys of the grants a yes to this card gives for the rest of its conversation, one for each rule that asked; none
/// for a card that gives none. A later call runs on them only when it has every one of its own.
pub(crate) fn lasting_keys(question: &Question) -> Vec<String> {
    match question {
        Question::Approval {
            data: Some(data), ..
        } => lasting_keys_of(data),
        _ => Vec::new(),
    }
}

/// The same keys from a card's data as its to-do keeps it.
pub(crate) fn lasting_keys_of(data: &Value) -> Vec<String> {
    let host = data["host"]
        .as_str()
        .filter(|_| data["lasts"] == "conversation");
    let codes = data["codes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str);
    host.map(|host| codes.map(|code| format!("lasting:{code}@{host}")).collect())
        .unwrap_or_default()
}

/// The card of a write the write rules ask about: `tool` creates or overwrites `raw`, with `bytes` bytes when known.
pub(crate) fn write_card(
    tool: &str,
    raw: &str,
    workdir: Option<&Path>,
    bytes: Option<usize>,
) -> Question {
    let target = redact::file_content(raw, false);
    let verb = match read::resolve(raw, workdir) {
        Some(path) if path.exists() => "overwrite",
        _ => "create",
    };
    let size = bytes
        .map(|bytes| format!(" ({bytes} bytes)"))
        .unwrap_or_default();
    Question::Approval {
        summary: format!("{tool}: {verb} {target}{size}"),
        target,
        code: None,
        data: None,
    }
}

/// The read rules over every target the call reads: a refusal of any blocks the call, else an address on this machine
/// or its private network makes the card: the engine's read of it reaches what a web page cannot.
fn readable(tool: &str, targets: &[String], roots: &Roots) -> Rule {
    if let Some(refusal) = targets
        .iter()
        .find_map(|target| read_refusal(target, roots))
    {
        return Rule::Block(refusal);
    }
    targets
        .iter()
        .find(|target| private_address(target))
        .map_or(Rule::Allow, |target| {
            let target = redact::url_credentials(target);
            Rule::Card(Question::Approval {
                summary: format!("{tool}: {target} is on this machine or its private network"),
                target,
                code: None,
                data: None,
            })
        })
}

/// Whether a web address names this machine or its private network by its host as written: an intranet name, or a
/// loopback, private, shared (100.64/10), link-local, unique-local, unspecified, multicast or reserved address. No
/// name is looked up. The engine's own gate (`isApprovalPublicUrl`) holds the same hosts private.
fn private_address(target: &str) -> bool {
    fn v4(ip: Ipv4Addr) -> bool {
        let [first, second, ..] = ip.octets();
        ip.is_loopback()
            || ip.is_private()
            || ip.is_link_local()
            || ip.is_unspecified()
            || (first == 100 && second & 0xc0 == 64)
            || first >= 224
    }
    let Ok(url) = Url::parse(target) else {
        return false;
    };
    match url.host() {
        // A single label resolves on the local network, and these suffixes are reserved for it (RFC 6761, 6762,
        // 8375); the parser leaves a final dot on.
        Some(Host::Domain(name)) => {
            let name = name.trim_end_matches('.');
            !name.contains('.')
                || [".localhost", ".local", ".internal", ".home.arpa"]
                    .iter()
                    .any(|suffix| name.ends_with(suffix))
        }
        Some(Host::Ipv4(ip)) => v4(ip),
        Some(Host::Ipv6(ip)) => {
            let first = ip.segments()[0];
            ip.is_loopback()
                || ip.is_unspecified()
                || first & 0xfe00 == 0xfc00
                || first & 0xffc0 == 0xfe80
                || ip.to_ipv4_mapped().is_some_and(v4)
        }
        None => false,
    }
}

/// The read rules' refusal of one target, or None when it may be read. A web address is read from the network, not
/// from this machine, and one the address parser does not take cannot be judged. A tree target names a folder whose
/// whole tree is read, and the rules judge the folder. A file or folder of a skill is the skill's role's alone:
/// skill_view knows the role, and on the engine the skill is also a file its other tools reach.
fn read_refusal(target: &str, roots: &Roots) -> Option<String> {
    let home = roots.home;
    if target.starts_with("http://") || target.starts_with("https://") {
        return Url::parse(target).is_err().then(|| unknown(target));
    }
    let path = Path::new(target.strip_prefix(TREE).unwrap_or(target));
    if !path.is_absolute() {
        return Some(unknown(target));
    }
    let display = redact::file_content(target.strip_prefix(TREE).unwrap_or(target), false);
    let written = read::normalize(path);
    let led = fs::canonicalize(path).unwrap_or_else(|_| written.clone());
    for path in [&written, &led] {
        if let Some(block) = read::blocked(path, home) {
            return Some(error(&block.refusal(&display)));
        }
        // The core's own read masks the values of such a file's assignments. The redaction of an engine result
        // (`wire::session`) does not know which file a text came from, so it does not.
        if read::is_secret_file(path) {
            return Some(format!(
                "Access denied: {display} holds secrets in its assignments, and their values are not shown here."
            ));
        }
        let led_home = fs::canonicalize(home);
        let skill = [Some(home), led_home.as_deref().ok()]
            .into_iter()
            .flatten()
            .find_map(|home| skills::kept_from(home, path, roots.role));
        if let Some(skill) = skill {
            return Some(format!(
                "Access denied: {display} is part of the skill '{skill}', which is not a skill of this agent's role ({}).",
                roots.role
            ));
        }
    }
    None
}

/// The write rules over every file the call writes: a refusal of any blocks the call, else one that asks makes the
/// card.
fn writable(tool: &str, targets: &[String], roots: &Roots) -> Rule {
    let mut card = None;
    for target in targets {
        if !Path::new(target).is_absolute() {
            return Rule::Block(unknown(target));
        }
        if let Err(refusal) = write::authorize(target, Some(roots.workdir), roots.home) {
            return Rule::Block(error(&refusal));
        }
        if card.is_none() && write::asks(target, Some(roots.workdir)) {
            card = Some(write_card(tool, target, Some(roots.workdir), None));
        }
    }
    card.map_or(Rule::Allow, Rule::Card)
}

/// The refusal of a target in a form the rules do not know: an address of the engine's own, a path it could not
/// resolve. What cannot be judged does not run.
fn unknown(target: &str) -> String {
    format!(
        "This call was not run: {} is not a file path or web address the rules here can judge.",
        redact::file_content(target, false)
    )
}

/// The words of a refusal object.
fn error(refusal: &Value) -> String {
    refusal["error"]
        .as_str()
        .map_or_else(|| refusal.to_string(), str::to_owned)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::json;

    use super::*;

    struct Place {
        workdir: PathBuf,
        home: PathBuf,
    }

    fn place(name: &str) -> Place {
        let root = std::env::temp_dir().join(format!(
            "lina-core-rule-{name}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let (workdir, home) = (root.join("work"), root.join("home"));
        fs::create_dir_all(&workdir).unwrap();
        fs::create_dir_all(&home).unwrap();
        Place {
            workdir: fs::canonicalize(workdir).unwrap(),
            home: fs::canonicalize(home).unwrap(),
        }
    }

    /// An `ask` as the engine sends it: the arguments, the tier and the targets its tool reports.
    fn asked(tool: &str, arguments: Value, tier: Tier, targets: Option<&[String]>) -> Ask {
        Ask {
            id: "a1".to_owned(),
            call: "call_1".to_owned(),
            tool: tool.to_owned(),
            arguments: arguments.as_object().unwrap().clone(),
            tier,
            targets: targets.map(<[String]>::to_vec),
            server: None,
        }
    }

    fn ruled(place: &Place, ask: &Ask) -> Rule {
        rule(
            ask,
            &Roots {
                workdir: &place.workdir,
                home: &place.home,
                scratch: None,
                role: "planner",
            },
        )
    }

    fn given(trust: Trust, secrets: &[&str]) -> Access {
        Access {
            trust,
            secrets: secrets.iter().map(|secret| (*secret).to_owned()).collect(),
        }
    }

    #[test]
    fn an_mcp_call_is_answered_by_its_servers_trust() {
        let servers = BTreeMap::from([
            ("open".to_owned(), given(Trust::Full, &[])),
            ("shut".to_owned(), given(Trust::Untrusted, &[])),
        ]);
        let long = "x".repeat(5_000);
        // A read tier and a tool name the table knows change nothing: only the server's trust answers.
        let ask = asked("task", json!({"text": long}), Tier::Read, None);

        assert!(matches!(served(&ask, "open", &servers), Rule::Allow));
        let Rule::Card(Question::Approval {
            target, summary, ..
        }) = served(&ask, "shut", &servers)
        else {
            panic!("an untrusted server's call is a card");
        };
        assert_eq!(target, "MCP server 'shut'");
        assert!(
            summary.starts_with("task on the untrusted MCP server 'shut' with {\"text\":\"x"),
            "{summary}"
        );
        assert!(summary.ends_with("x... [arguments truncated]"), "{summary}");
        assert!(summary.chars().count() < 1_300, "{summary}");
        let Rule::Block(reason) = served(&ask, "other", &servers) else {
            panic!("a server the turn was not given is blocked");
        };
        assert!(reason.contains("MCP server 'other'"), "{reason}");
    }

    #[test]
    fn an_mcp_card_masks_the_servers_values_before_it_cuts_and_the_credentials_of_a_url() {
        let servers = BTreeMap::from([(
            "shut".to_owned(),
            given(Trust::Untrusted, &["plum-orchard-42"]),
        )]);
        // The value starts a few characters before the cut, which would otherwise leave its first part shown.
        let arguments = json!({
            "a": "https://someone:hunter2@example.test/x",
            "b": format!("{}plum-orchard-42", "x".repeat(1_135)),
        });
        let at = arguments.to_string().find("plum").unwrap();
        assert!((1_180..1_199).contains(&at), "{at}");

        let Rule::Card(Question::Approval { summary, .. }) = served(
            &asked("mcp__shut_send", arguments, Tier::Write, None),
            "shut",
            &servers,
        ) else {
            panic!("an untrusted server's call is a card");
        };

        assert!(!summary.contains("plum"), "{summary}");
        assert!(!summary.contains("hunter2"), "{summary}");
    }

    fn command(place: &Place, text: &str) -> Rule {
        ruled(
            place,
            &asked("bash", json!({"command": text}), Tier::Exec, None),
        )
    }

    fn read(place: &Place, targets: &[String]) -> Rule {
        ruled(place, &asked("read", json!({}), Tier::Read, Some(targets)))
    }

    fn write(place: &Place, tool: &str, targets: &[String]) -> Rule {
        ruled(place, &asked(tool, json!({}), Tier::Write, Some(targets)))
    }

    fn at(path: &Path) -> String {
        path.to_str().unwrap().to_owned()
    }

    fn tree(path: &Path) -> String {
        format!("{TREE}{}/", path.display())
    }

    fn blocked(rule: Rule) -> String {
        match rule {
            Rule::Block(why) => why,
            Rule::Allow => panic!("allowed"),
            Rule::Card(_) => panic!("asked"),
        }
    }

    fn card(rule: Rule) -> String {
        match rule {
            Rule::Card(question) => question.asked().what,
            Rule::Allow => panic!("allowed"),
            Rule::Block(why) => panic!("blocked: {why}"),
        }
    }

    #[test]
    fn a_hardline_command_is_blocked_with_the_rules_reason() {
        let place = place("hardline");
        let why = blocked(command(&place, "rm -rf /"));
        let command::Verdict::Refused(expected) = command::verdict("rm -rf /", &[]) else {
            panic!("the floor refuses rm -rf /");
        };
        assert_eq!(why, expected);
    }

    #[test]
    fn a_command_the_danger_rules_ask_about_is_a_card_and_a_plain_one_runs() {
        let place = place("asking");
        let text = "git push --force origin main";
        let command::Verdict::Asks(hit) = command::verdict(text, &[]) else {
            panic!("a force push asks");
        };
        assert_eq!(card(command(&place, text)), hit.why);
        assert!(matches!(command(&place, "ls -la"), Rule::Allow));
        blocked(ruled(
            &place,
            &asked("bash", json!({"cmd": "ls"}), Tier::Exec, None),
        ));
    }

    #[test]
    fn a_command_that_writes_outside_the_scratch_folder_is_a_card_where_nothing_holds_it() {
        let outside = "echo x > /srv/elsewhere/note";
        // A LINA home is under the user's home folder, which the scan reads as `~/...`; one elsewhere is read as it is.
        let under_home = std::env::home_dir().unwrap().join(".lina/scratch/c1");
        for scratch in [under_home.as_path(), Path::new("/var/lina/scratch/c1")] {
            let inside = format!("echo x > {}/note", scratch.display());
            assert_eq!(
                card(command_rule(outside, Some(scratch), false)),
                SCRATCH_ONLY
            );
            assert!(
                matches!(command_rule(&inside, Some(scratch), false), Rule::Allow),
                "{inside}"
            );
            // Held by the operating system, the write fails as the command runs.
            assert!(matches!(
                command_rule(outside, Some(scratch), true),
                Rule::Allow
            ));
        }
        // A turn with no scratch folder has no such rule.
        assert!(matches!(command_rule(outside, None, false), Rule::Allow));
    }

    /// `{"path": "src,<home>/vault"}` for grep and glob: the engine splits the list and reports each folder it searches.
    #[test]
    fn a_search_that_names_a_credential_store_in_a_list_is_blocked() {
        let place = place("search");
        let store = place.home.join("vault");
        fs::create_dir_all(&store).unwrap();
        let src = place.workdir.join("src");
        fs::create_dir_all(&src).unwrap();
        for tool in ["grep", "glob"] {
            let ask = asked(
                tool,
                json!({}),
                Tier::Read,
                Some(&[tree(&src), tree(&store)]),
            );
            let why = blocked(ruled(&place, &ask));
            assert!(why.contains("credential store"), "{tool}: {why}");
        }
        assert!(matches!(read(&place, &[tree(&src)]), Rule::Allow));
    }

    /// `@~/.lina/.env`: the engine strips the `@` and reports the file it reads.
    #[test]
    fn a_read_of_an_environment_file_is_blocked() {
        let place = place("env");
        let env = place.home.join(".env");
        fs::write(&env, "TOKEN=x\n").unwrap();
        let why = blocked(read(&place, &[at(&env)]));
        assert!(why.contains("environment file"), "{why}");
        let notes = place.workdir.join("notes.md");
        fs::write(&notes, "hello\n").unwrap();
        assert!(matches!(read(&place, &[at(&notes)]), Rule::Allow));
    }

    #[test]
    fn a_read_of_a_secret_rc_file_is_blocked_and_says_its_values_are_not_shown() {
        let place = place("rc");
        let rc = place.workdir.join(".bashrc");
        fs::write(&rc, "export TOKEN=x\n").unwrap();
        let why = blocked(read(&place, &[at(&rc)]));
        assert!(why.contains("values are not shown here"), "{why}");
    }

    #[test]
    fn a_web_address_is_read_and_a_target_the_rules_do_not_know_is_blocked() {
        let place = place("forms");
        // The address the lina entry sends for a read of a public page, whose tool reports no target.
        assert!(matches!(
            read(&place, &["https://example.com/a".to_owned()]),
            Rule::Allow
        ));
        for target in [
            "skill://notes",
            "notes.md",
            "ssh://host/etc/passwd",
            "www.example.com/a",
            // A resource of an MCP server, whose `ask` names no server: no trust would answer it.
            "mcp://notes/today",
        ] {
            let why = blocked(read(&place, &[target.to_owned()]));
            assert!(why.contains("rules here can judge"), "{target}: {why}");
        }
    }

    #[test]
    fn a_read_of_an_address_on_this_machine_or_its_private_network_is_a_card() {
        let place = place("private");
        for address in [
            "http://localhost:8080/x",
            "http://LOCALHOST./x",
            "http://api.localhost/x",
            "http://127.0.0.1:8080/x",
            "http://127.1/x",
            "http://2130706433/x",
            "https://10.1.2.3/x",
            "http://172.16.0.1/x",
            "http://172.31.255.255/x",
            "http://192.168.1.1/x",
            "http://169.254.169.254/latest/meta-data",
            "http://0.0.0.0/x",
            "http://[::1]/x",
            "http://[::]/x",
            "http://[fe80::1]/x",
            "http://[fd00::1]/x",
            "http://[::ffff:127.0.0.1]/x",
            "http://metadata.google.internal/x",
            "http://100.100.100.200/x",
            "http://224.0.0.1/x",
            "http://255.255.255.255/x",
            "http://nas.local/",
            "http://printer.home.arpa/",
            "http://router/",
        ] {
            let what = card(read(&place, &[address.to_owned()]));
            assert!(what.contains("private network"), "{address}: {what}");
        }
        for address in [
            "https://example.com/a",
            "http://172.32.0.1/x",
            "http://8.8.8.8/x",
            "http://[2001:db8::1]/x",
            "http://localhost.example.com/x",
            "http://100.63.0.1/x",
            "http://100.128.0.1/x",
        ] {
            assert!(
                matches!(read(&place, &[address.to_owned()]), Rule::Allow),
                "{address}"
            );
        }
        let what = card(read(&place, &["http://user:pw@127.0.0.1/x".to_owned()]));
        assert!(!what.contains("pw"), "{what}");
    }

    #[test]
    fn a_write_to_a_credential_file_is_blocked_with_the_rules_reason() {
        let place = place("credential");
        let raw = at(&place.home.join(".env"));
        let Err(refusal) = write::authorize(&raw, Some(&place.workdir), &place.home) else {
            panic!("the write rules refuse the home's .env");
        };
        assert_eq!(blocked(write(&place, "write", &[raw])), error(&refusal));
    }

    /// `[AGENTS.md]` for write and `[AGENTS.md#1A2B]` in an edit: the engine unwraps the header and reports the file.
    #[test]
    fn a_write_to_an_instruction_file_is_a_card_and_a_plain_write_is_allowed() {
        let place = place("instruction");
        let agents = at(&place.workdir.join("AGENTS.md"));
        let notes = at(&place.workdir.join("notes.md"));
        assert_eq!(
            card(write(&place, "write", std::slice::from_ref(&agents))),
            format!("write: create {agents}")
        );
        assert_eq!(
            card(write(&place, "edit", &[notes.clone(), agents.clone()])),
            format!("edit: create {agents}")
        );
        assert!(matches!(write(&place, "write", &[notes]), Rule::Allow));
        let why = blocked(write(&place, "write", &["AGENTS.md".to_owned()]));
        assert!(why.contains("rules here can judge"), "{why}");
    }

    #[test]
    fn a_call_whose_tool_reports_no_targets_is_blocked_unless_it_touches_no_file() {
        let place = place("untargeted");
        for tool in FREE {
            let ask = asked(tool, json!({}), Tier::Read, None);
            assert!(matches!(ruled(&place, &ask), Rule::Allow), "{tool}");
        }
        let edit = asked("edit", json!({"input": "PUT 1:\n+x"}), Tier::Write, None);
        assert_eq!(
            blocked(ruled(&place, &edit)),
            "The tool edit is not available here: it did not say which files this call touches."
        );
        let exec = asked("read", json!({}), Tier::Exec, Some(&[at(&place.workdir)]));
        blocked(ruled(&place, &exec));
    }

    fn lasting(text: &str, lasting: Lasting) -> Option<String> {
        let command::Verdict::Asks(hit) = command::verdict(text, &[]) else {
            panic!("the danger rules ask about {text}");
        };
        let keys = lasting_keys(&command_card(text, hit, lasting));
        (!keys.is_empty()).then(|| keys.join(" "))
    }

    #[test]
    fn a_yes_over_ssh_lasts_for_its_rule_on_that_machine_only() {
        assert_eq!(
            lasting("ssh build-host 'rm -rf ~/work/tmp/x'", Lasting::EveryRule).as_deref(),
            Some("lasting:recursive_delete@build-host")
        );
        assert_eq!(
            lasting(
                "timeout --kill-after=5 -s9 30 ssh -o BatchMode=yes -i ~/.ssh/key me@build-host 'rm -rf /srv/tmp/x'",
                Lasting::EveryRule
            )
            .as_deref(),
            Some("lasting:delete_in_root@me@build-host lasting:recursive_delete@me@build-host")
        );
        for local in [
            // Asked about on this machine: one yes, one call.
            "rm -rf ~/work/tmp/x",
            "git push --force origin main",
            // The danger is not in what the ssh call sends.
            "ssh build-host 'ls' && rm -rf ~/work/tmp/x",
            "rm -rf ~/work/tmp/x; ssh build-host true",
            // Another danger outside the ssh call, and a redirection the local shell makes.
            "ssh build-host 'rm -rf ~/work/tmp/x'; systemctl restart web",
            "ssh build-host cat backup > ~/.bashrc",
            // A command substitution the local shell runs before ssh starts.
            "ssh build-host \"echo $(systemctl restart web)\"",
            "ssh build-host \"rm -rf ~/work/tmp/x\"",
            "ssh build-host rm -rf ~/work/tmp/x",
            "ssh -o ProxyCommand=$(cmd) build-host 'rm -rf ~/x'",
            "ssh -o ProxyCommand=evil build-host 'rm -rf ~/x'",
            "ssh -F ./made-up-config build-host 'rm -rf ~/x'",
            // Another port, user or hop can be another machine behind the same name.
            "ssh -p 2201 build-host 'rm -rf ~/x'",
            "ssh -o Port=2202 build-host 'rm -rf ~/x'",
            "ssh -l other build-host 'rm -rf ~/x'",
            "ssh -J hop build-host 'rm -rf ~/x'",
            // A redirection or an expansion of this machine inside a `timeout` option.
            "timeout -k1>~/.bashrc 30 ssh build-host 'rm -rf ~/x'",
            "timeout -k$(rm -rf ~/y) 30 ssh build-host 'rm -rf ~/x'",
            // A newline outside the quotes starts a command of this machine.
            "ssh\neval 'rm -rf ~/work/tmp/x'",
            "ssh build-host echo `rm -rf ~/work/tmp/x`",
            // No one machine as written.
            "for h in a b; do ssh $h 'rm -rf ~/work/tmp/x'; done",
            "ssh one 'rm -rf ~/x' && ssh two 'rm -rf ~/x'",
        ] {
            assert_eq!(lasting(local, Lasting::EveryRule), None, "{local}");
        }
        let restart = "ssh build-host 'systemctl restart web'";
        assert_eq!(
            lasting(restart, Lasting::EveryRule).as_deref(),
            Some("lasting:system_service@build-host")
        );
        assert_eq!(lasting(restart, Lasting::FileChanges), None);
        // The card of a yes that grants two rules names both.
        let both = "ssh build-host 'rm -rf ~/work/tmp/x && systemctl restart web'";
        let command::Verdict::Asks(hit) = command::verdict(both, &[]) else {
            panic!("asks");
        };
        let what = command_card(both, hit, Lasting::EveryRule).asked().what;
        assert!(
            what.contains("recursive delete") && what.contains("stop/restart system service"),
            "{what}"
        );
        // Two rules in one ssh call: the card names both, and a later call needs a yes to each of its own.
        assert_eq!(
            lasting(
                "ssh build-host 'rm -rf ~/work/tmp/x && systemctl restart web'",
                Lasting::EveryRule
            )
            .as_deref(),
            Some("lasting:recursive_delete@build-host lasting:system_service@build-host")
        );
        assert!(lasting("ssh build-host 'rm -rf ~/x'", Lasting::FileChanges).is_some());
    }

    #[test]
    fn a_lasting_card_names_the_machine_and_the_conversation() {
        let text = "ssh build-host 'rm -rf ~/work/tmp/x'";
        let command::Verdict::Asks(hit) = command::verdict(text, &[]) else {
            panic!("asks");
        };
        let asked = command_card(text, hit, LASTING).asked();
        assert_eq!(asked.code, Some("recursive_delete"));
        assert_eq!(
            asked.data,
            Some(
                json!({"host": "build-host", "lasts": "conversation", "codes": ["recursive_delete"]})
            )
        );
        assert!(asked.what.contains("on build-host"), "{}", asked.what);
        assert!(
            asked.what.contains("until this conversation ends"),
            "{}",
            asked.what
        );
    }
}
