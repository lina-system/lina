// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! A `psyche-worker` for tests, which `site.rs` compiles. The real one only reads public addresses,
//! so this one reads `https://<name>/<path>` from the test's web site. Every other tool goes to
//! the real worker. It is no shell script, because macOS hides the environment of its own shell
//! and Psyche then cannot tell whether a process is the one it started.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::os::unix::process::CommandExt;
use std::process::{Command, exit};
use std::{env, fs};

fn main() {
    // The version, the site and the real worker, each in one line.
    let settings = env::current_exe().unwrap().with_extension("settings");
    let settings = fs::read_to_string(settings).unwrap();
    let [version, site, real] = settings.lines().collect::<Vec<_>>()[..] else {
        panic!("the settings of the test's worker");
    };
    eprintln!("psyche-worker/2 {version}");
    let mut request = vec![];
    io::stdin().read_to_end(&mut request).unwrap();
    let Some((length, rest)) = request.split_first_chunk::<4>() else {
        return;
    };
    let (name, args) = rest.split_at(u32::from_be_bytes(*length) as usize);
    if name == b"web_fetch" {
        let args = String::from_utf8_lossy(args);
        let url = args.split("\"url\":\"").nth(1).unwrap();
        let place = url.split('"').next().unwrap().split("://").nth(1).unwrap();
        let (status, text) = get(site, place);
        if status == "200" {
            return print!("{text}");
        }
        print!(
            "Web lookup failed: the server answered HTTP {status}. Try another address, or \
             continue without the web and say what is unverified."
        );
        exit(2);
    }
    if real.is_empty() {
        exit(1);
    }
    let (stdin, mut to) = io::pipe().unwrap();
    to.write_all(&request).unwrap();
    drop(to);
    // It has been greeted already.
    let args = env::args().skip(1).filter(|arg| arg != "--handshake");
    panic!("{}", Command::new(real).args(args).stdin(stdin).exec());
}

fn get(site: &str, place: &str) -> (String, String) {
    let mut stream = TcpStream::connect(site).unwrap();
    write!(stream, "GET /{place} HTTP/1.1\r\nHost: {site}\r\n\r\n").unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    let (head, text) = reply.split_once("\r\n\r\n").unwrap();
    (head.split(' ').nth(1).unwrap().into(), text.into())
}
