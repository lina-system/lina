// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! A web site on this computer, and a `psyche-worker` that reads it. No real site has
//! the names of the tests, so this one serves `https://<name>/<path>` from the site and leaves every
//! other tool to the real one, if there is one. The tests of `lina-core` use both too.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::{fs, thread};

#[derive(Default)]
pub struct Visits {
    pages: HashMap<String, Page>,
    /// The path of every request, with what follows it.
    pub asked: Vec<String>,
    /// How many clients left before their page had come.
    pub left: usize,
}

#[derive(Clone)]
pub enum Page {
    Text(String),
    Status(u16),
    /// Nothing comes until the client leaves.
    Hang,
}

#[derive(Clone)]
pub struct Site {
    pub url: String,
    visits: Arc<Mutex<Visits>>,
}

fn lock(visits: &Mutex<Visits>) -> MutexGuard<'_, Visits> {
    visits.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Site {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let visits = Arc::<Mutex<Visits>>::default();
        let shared = visits.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let visits = shared.clone();
                thread::spawn(move || serve(stream, &visits));
            }
        });
        Self { url, visits }
    }

    /// `place` is the address without its scheme.
    pub fn page(&self, place: &str, page: Page) {
        self.visits().pages.insert(format!("/{place}"), page);
    }

    pub fn text(&self, place: &str, text: &str) {
        self.page(place, Page::Text(text.into()));
    }

    pub fn visits(&self) -> MutexGuard<'_, Visits> {
        lock(&self.visits)
    }

    /// Puts the worker of the test there. Another process copies it, because Linux refuses to start
    /// a program while one that began meanwhile still has it open for writing.
    pub fn worker(&self, program: &Path, version: &str, real: Option<&Path>) {
        static BUILT: OnceLock<PathBuf> = OnceLock::new();
        let built = BUILT.get_or_init(|| {
            let built = Path::new(env!("CARGO_TARGET_TMPDIR")).join("web_worker");
            let new = built.with_extension(std::process::id().to_string());
            let mut rustc = Command::new("rustc");
            rustc.args(["--edition", "2024", "-o"]).arg(&new);
            // The tests of `lina-core` are in another folder.
            let source = "crates/lina-psyche-bridge/tests/programs/web_worker.rs";
            let above = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors();
            let mut sources = above.map(|folder| folder.join(source));
            rustc.arg(sources.find(|source| source.exists()).unwrap());
            assert!(rustc.status().unwrap().success());
            // Another test program can build the same at this time.
            fs::rename(new, &built).unwrap();
            built
        });
        let real = real.map(|real| real.display().to_string());
        let site = self.url.trim_start_matches("http://");
        let settings = format!("{version}\n{site}\n{}\n", real.unwrap_or_default());
        fs::write(program.with_extension("settings"), settings).unwrap();
        let mut copy = Command::new("/bin/cp");
        copy.arg(built).arg(program);
        assert!(copy.status().unwrap().success());
    }
}

fn serve(mut stream: TcpStream, visits: &Mutex<Visits>) {
    let mut from = BufReader::new(stream.try_clone().unwrap());
    let mut first = String::new();
    from.read_line(&mut first).unwrap_or_default();
    loop {
        let mut line = String::new();
        if from.read_line(&mut line).unwrap_or_default() == 0 {
            return;
        }
        if line.trim().is_empty() {
            break;
        }
    }
    let path = first.split(' ').nth(1).unwrap_or_default().to_owned();
    let page = {
        let mut visits = lock(visits);
        visits.asked.push(path.clone());
        let place = path.split('?').next().unwrap_or_default();
        visits.pages.get(place).cloned()
    };
    let (status, text) = match page {
        Some(Page::Hang) => {
            let _ = stream.read(&mut [0]);
            lock(visits).left += 1;
            return;
        }
        Some(Page::Text(text)) => (200, text),
        Some(Page::Status(status)) => (status, String::new()),
        None => (404, String::new()),
    };
    let kind = if text.starts_with('{') {
        "application/json"
    } else if text.starts_with('<') {
        "text/html; charset=utf-8"
    } else {
        "text/plain"
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status} It\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
        text.len()
    );
}
