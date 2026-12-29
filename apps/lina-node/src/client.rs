// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Outbound, single-slot worker. Only a locally configured leaf executable can
//! run. The core supplies data on stdin, never a command or arguments.

use crate::{
    digest::{hex, sha256},
    http::{self, Response},
    json::{Value, invalid, parse, quote},
    spool::{Held, Record, Spool, uuid},
};
use lina_contract::{NodeId, node::Claim};
use std::{
    env,
    fs::File,
    io::{self, Read, Seek, Write},
    net::SocketAddr,
    os::fd::{AsFd, OwnedFd},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

// Match the reference node. Assembling predecessor files alone can take 120s.
const POLL_TIMEOUT: Duration = Duration::from_secs(300);
const TIMEOUT: Duration = Duration::from_secs(15);
const RETRY: Duration = Duration::from_millis(500);
const MAX_OUTPUT: u64 = 128 * 1024;

struct Client {
    addr: SocketAddr,
    node: NodeId,
    token: String,
    spool: Spool,
    tool: String,
    executable: String,
    result_route: bool,
}

pub fn serve(args: &[String]) -> io::Result<()> {
    let [addr, node, dir, tool, executable, options @ ..] = args else {
        return Err(invalid());
    };
    let result_route = match options {
        [] => false,
        [flag] if flag == "--result" => true,
        _ => return Err(invalid()),
    };
    let addr: SocketAddr = addr.parse().map_err(|_| invalid())?;
    if !addr.ip().is_loopback() {
        return Err(io::Error::other("plain HTTP requires a loopback endpoint"));
    }
    let token = env::var("LINA_NODE_TOKEN").map_err(|_| io::Error::other("missing node token"))?;
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(invalid());
    }
    let node = NodeId::new(node.as_str()).map_err(|_| invalid())?;
    let binding = hex(&sha256(format!("{addr}\0{node}\0{token}").as_bytes()));
    let spool = Spool::open(Path::new(dir), node.clone(), binding)?;
    Client {
        addr,
        node,
        token,
        spool,
        tool: tool.clone(),
        executable: executable.clone(),
        result_route,
    }
    .run()
}

enum Delivery {
    Recorded,
    Stale,
}

impl Client {
    fn post(
        &self,
        path: &str,
        claim: Option<&str>,
        body: &str,
        timeout: Duration,
    ) -> io::Result<Response> {
        http::post(self.addr, &self.token, path, claim, body, timeout)
    }

    fn run(&self) -> io::Result<()> {
        let mut pending = self.spool.load()?;
        loop {
            let exit = match &pending {
                Some(Record::Exit(claim)) => Some(claim),
                Some(report @ (Record::End(held, ..) | Record::Result(held, _))) => {
                    let stale = match self.deliver(report) {
                        Ok(Delivery::Recorded) => false,
                        Ok(Delivery::Stale) => true,
                        Err(_) => {
                            // A lost reply still owns capacity. Honor a stop during recovery.
                            thread::sleep(RETRY);
                            if !self
                                .poll(Some(held), None)
                                .is_ok_and(|a| a.stops(&held.claim))
                            {
                                continue;
                            }
                            true
                        }
                    };
                    if stale {
                        let exit = Record::Exit(held.claim.clone());
                        self.spool.store(&exit)?;
                        pending = Some(exit);
                    } else {
                        self.spool.clear()?;
                        pending = None;
                    }
                    continue;
                }
                None => None,
            };
            let Ok(answer) = self.poll(None, exit) else {
                thread::sleep(RETRY);
                continue;
            };
            if exit.is_some() {
                self.spool.clear()?;
                pending = None;
            }
            let answer = if let Some(offer) = &answer.prepare {
                let Some(started) = self.prepare(offer, &answer)? else {
                    continue;
                };
                started
            } else {
                answer
            };
            if let Some(job) = &answer.job {
                let report = self.execute(job, &answer)?;
                self.spool.store(&report)?;
                pending = Some(report);
            } else {
                self.wait(answer);
            }
        }
    }

    fn prepare(&self, offer: &Value, poll: &Answer) -> io::Result<Option<Answer>> {
        let run = offer.field("run")?.text()?;
        let key = offer.field("claim")?.text()?;
        let held = Held::new(&self.node, run, key)?;
        let task = offer.field("task")?.text()?;
        uuid(task)?;
        // The headless adapter can observe only a local tool with no checkout or kit.
        // Hash the local runtime tuple just as the core does in goals::runtime::setup.
        let inputs = format!("[{},null,null,null,null]", quote(&self.tool));
        let setup = hex(&sha256(inputs.as_bytes()));
        let available = !poll.stops(&held.claim)
            && offer.field("tool").and_then(Value::text).ok() == Some(&self.tool)
            && offer.field("setup")?.text()? == setup
            && ["repo", "base", "branch", "kit", "gpu", "workspace_head"]
                .iter()
                .all(|field| matches!(offer.get(field), None | Some(Value::Null)))
            && std::fs::metadata(&self.executable)
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
        let ids = format!(r#""run":"{run}","claim":"{key}""#);
        let body = if available {
            format!(
                r#"{{"start":{{{ids},"observed":{{"node":"{}","setup":"{setup}"}}}}}}"#,
                env!("CARGO_PKG_VERSION")
            )
        } else {
            format!(r#"{{"release":{{{ids}}}}}"#)
        };
        // A lost start response may follow an accepted claim. Retry that exact
        // request without offering capacity or executing any input twice.
        loop {
            match self.post("/poll", None, &body, POLL_TIMEOUT) {
                Ok(r) if r.status == 200 => {
                    if !available {
                        return Ok(None);
                    }
                    let answer = Answer::decode(&r.body)?;
                    let Some(job) = &answer.job else {
                        return Ok(None);
                    };
                    if job.field("run")?.text()? != run
                        || job.field("claim")?.text()? != key
                        || job.field("task")?.text()? != task
                        || job.field("tool")?.text()? != self.tool
                    {
                        return Err(invalid());
                    }
                    return Ok(Some(answer));
                }
                Ok(r) if r.status < 500 => return Err(invalid()),
                _ => thread::sleep(RETRY),
            }
        }
    }

    fn wait(&self, answer: Answer) {
        let deadline = Instant::now() + answer.interval;
        if let Some(epoch) = answer.epoch
            && let Ok(r) = self.post("/wait", None, &quote(&epoch), answer.interval)
            && r.status == 200
            && let Ok(Value::String(id)) = parse(&r.body)
            && id == epoch
        {
            return;
        }
        thread::sleep(deadline.saturating_duration_since(Instant::now()));
    }

    fn execute(&self, job: &Value, answer: &Answer) -> io::Result<Record> {
        let held = Held::new(
            &self.node,
            job.field("run")?.text()?,
            job.field("claim")?.text()?,
        )?;
        if answer.stops(&held.claim) {
            return Ok(Record::Exit(held.claim));
        }
        let mut worker = Worker::start(self, held, job)?;
        let mut interval = answer.interval;
        loop {
            let deadline = Instant::now() + interval;
            loop {
                if let Some(report) = worker.finished(self.result_route)? {
                    return Ok(report);
                }
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                thread::sleep(remaining.min(Duration::from_millis(10)));
            }
            match self.poll(Some(&worker.held), None) {
                Ok(update) if update.stops(&worker.held.claim) => {
                    worker.stop()?;
                    return Ok(Record::Exit(worker.held.claim.clone()));
                }
                Ok(update) => interval = update.interval,
                Err(_) => interval = interval.min(RETRY),
            }
        }
    }

    fn poll(&self, held: Option<&Held>, exit: Option<&Claim>) -> io::Result<Answer> {
        let claims = held
            .map(|h| format!(r#"{{"run":"{}","claim":"{}"}}"#, h.claim.run, h.key))
            .unwrap_or_default();
        let exited = exit
            .map(|c| {
                format!(
                    r#"{{"run":"{}","claim_hash":"{}"}}"#,
                    c.run,
                    hex(&c.claim_hash)
                )
            })
            .unwrap_or_default();
        let body = format!(
            concat!(
                r#"{{"build":"{}","tools":[{}],"room":{},"claims":[{}],"exited":[{}],"accepts_wait":true,"#,
                r#""facts":{{"os":"{}","arch":"{}","cpus":{},"memory":0,"slots":1,"steady":false,"fast_link":false}}}}"#
            ),
            env!("CARGO_PKG_VERSION"),
            quote(&self.tool),
            u8::from(held.is_none()),
            claims,
            exited,
            env::consts::OS,
            env::consts::ARCH,
            thread::available_parallelism().map_or(1, usize::from)
        );
        let r = self.post("/poll", None, &body, POLL_TIMEOUT)?;
        if r.status != 200 {
            return Err(invalid());
        }
        Answer::decode(&r.body)
    }

    fn deliver(&self, record: &Record) -> io::Result<Delivery> {
        let (held, body, register, result) = match record {
            Record::Result(h, b) => (h, b, false, true),
            Record::End(h, b, register) => (h, b, *register, false),
            Record::Exit(_) => unreachable!(),
        };
        let end = format!("/runs/{}/end", held.claim.run);
        let mut path = if result {
            "/result".to_string()
        } else {
            end.clone()
        };
        if register {
            path.push_str("-report");
        }
        loop {
            let r = self.post(&path, Some(&held.key), body, TIMEOUT)?;
            if r.status == 409
                && let Some(error) = parse(&r.body)?.get("error")
                && error.field("code")?.text()? == "stale_claim"
            {
                return Ok(Delivery::Stale);
            }
            if register || r.digest.is_some() || r.outcome.is_some() {
                if r.digest.as_deref() != Some(&hex(&sha256(body.as_bytes()))) {
                    return Err(invalid());
                }
                match (r.status, r.outcome.as_deref()) {
                    (202, Some("pending")) if register && path != end => {
                        path = end.clone();
                        continue;
                    }
                    (204, Some("recorded" | "unknown")) => return Ok(Delivery::Recorded),
                    _ => return Err(invalid()),
                }
            }
            return if r.status == 204 || (result && r.status == 200) {
                Ok(Delivery::Recorded)
            } else {
                Err(invalid())
            };
        }
    }
}

struct Answer {
    interval: Duration,
    epoch: Option<String>,
    stop: Vec<String>,
    job: Option<Value>,
    prepare: Option<Value>,
}

impl Answer {
    fn decode(body: &str) -> io::Result<Self> {
        let Value::Object(mut fields) = parse(body)? else {
            return Err(invalid());
        };
        let Some(Value::Number(lease)) = fields.remove("lease") else {
            return Err(invalid());
        };
        let interval = Duration::try_from_secs_f64(lease / 3.)
            .map_err(|_| invalid())?
            .min(TIMEOUT);
        if interval.is_zero() {
            return Err(invalid());
        }
        let Some(Value::Array(ids)) = fields.remove("stop") else {
            return Err(invalid());
        };
        let mut stop = Vec::new();
        for value in ids {
            let id = value.text()?;
            uuid(id)?;
            stop.push(id.to_owned());
        }
        let job = match fields.remove("run") {
            Some(Value::Null) => None,
            Some(v @ Value::Object(_)) => Some(v),
            _ => return Err(invalid()),
        };
        let prepare = match fields.remove("prepare") {
            None | Some(Value::Null) => None,
            Some(v @ Value::Object(_)) if job.is_none() => Some(v),
            _ => return Err(invalid()),
        };
        let epoch = match fields.remove("queue_epoch") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                uuid(&s)?;
                Some(s)
            }
            _ => return Err(invalid()),
        };
        Ok(Self {
            interval,
            epoch,
            stop,
            prepare,
            job,
        })
    }

    fn stops(&self, c: &Claim) -> bool {
        self.stop
            .iter()
            .any(|s| s.eq_ignore_ascii_case(c.run.as_str()))
    }
}

/// Keep the real Child handle in a small supervisor so even SIGKILL of the
/// network client closes the control socket and causes a kill followed by wait.
/// Never signal a PID read from disk, which could now identify another process.
pub fn supervise(program: &std::ffi::OsStr) -> io::Result<i32> {
    let mut control = UnixStream::from(io::stderr().as_fd().try_clone_to_owned()?);
    control.set_nonblocking(true)?;
    if !matches!(control.read(&mut [0]), Err(e) if e.kind()==io::ErrorKind::WouldBlock) {
        return Ok(1);
    }
    let mut worker = Command::new(program)
        .env_clear()
        .stderr(Stdio::null())
        .spawn()?;
    loop {
        if let Some(status) = worker.try_wait()? {
            return Ok(status.code().unwrap_or(1));
        }
        match control.read(&mut [0]) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10))
            }
            _ => {
                worker.kill()?;
                worker.wait()?;
                return Ok(1);
            }
        }
    }
}

struct Worker {
    held: Held,
    register: bool,
    child: Child,
    control: Option<UnixStream>,
    output: File,
}

impl Worker {
    fn start(client: &Client, held: Held, job: &Value) -> io::Result<Self> {
        if job.field("tool")?.text()? != client.tool {
            return Err(invalid());
        }
        let register = match job.get("supports_end_report") {
            None => false,
            Some(Value::Bool(b)) => *b,
            _ => return Err(invalid()),
        };
        let mut input = client.spool.scratch()?;
        input.write_all(job.field("brief")?.text()?.as_bytes())?;
        input.rewind()?;
        let output = client.spool.output()?;
        let (control, monitor) = UnixStream::pair()?;
        // Reserve the claim on disk before spawn. Only recovery can submit
        // this stopped report. A normal exit replaces it with the final bytes.
        client.spool.store(&Self::report(
            &held,
            register,
            client.result_route,
            None,
            None,
            "stopped",
        ))?;
        let child = Command::new(env::current_exe()?)
            .arg("--supervise")
            .arg(&client.executable)
            .env_clear()
            .stdin(input)
            .stdout(output.try_clone()?)
            .stderr(Stdio::from(OwnedFd::from(monitor)))
            .spawn()?;
        Ok(Self {
            held,
            register,
            child,
            control: Some(control),
            output,
        })
    }

    fn finished(&mut self, result_route: bool) -> io::Result<Option<Record>> {
        let Some(status) = self.child.try_wait()? else {
            return Ok(None);
        };
        self.output.rewind()?;
        let mut bytes = Vec::new();
        Read::by_ref(&mut self.output)
            .take(MAX_OUTPUT + 1)
            .read_to_end(&mut bytes)?;
        let result = if bytes.len() as u64 > MAX_OUTPUT {
            None
        } else {
            String::from_utf8(bytes).ok()
        };
        let code = if result.is_none() {
            Some(1)
        } else {
            status.code()
        };
        Ok(Some(Self::report(
            &self.held,
            self.register,
            result_route,
            code,
            result.as_deref(),
            "exit",
        )))
    }

    fn report(
        h: &Held,
        register: bool,
        result_route: bool,
        code: Option<i32>,
        result: Option<&str>,
        cause: &str,
    ) -> Record {
        let code = code.map_or_else(|| "null".to_string(), |v| v.to_string());
        let value = result.map_or_else(|| "null".to_string(), quote);
        if result_route {
            let body = format!(
                r#"{{"run":"{}","node":{},"claim_hash":"{}","result":{},"exit_code":{}}}"#,
                h.claim.run,
                quote(h.claim.node.as_str()),
                hex(&h.claim.claim_hash),
                value,
                code
            );
            Record::Result(h.clone(), body)
        } else {
            let body = format!(
                r#"{{"claim":"{}","cause":"{cause}","exit_code":{},"result":{},"head":null}}"#,
                h.key, code, value
            );
            Record::End(h.clone(), body, register)
        }
    }

    fn stop(&mut self) -> io::Result<()> {
        drop(self.control.take());
        self.child.wait()?;
        Ok(())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.stop();
        }
    }
}
