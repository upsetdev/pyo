#![allow(clippy::new_without_default)]

//! A fake machine for tests: a temporary directory as its root, tools that
//! answer from a table and record each call, downloads with canned
//! answers, a clock that moves only when asked, and a signature check that
//! says yes or no.

use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap},
    io,
    rc::Rc,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

use pyo_verify::version::Version;

use crate::{
    release::{Build, Signed},
    sys::{Clock, Ctx, Get, Handover, Log, Out, Runner, Transport},
    ui::{Ui, sink},
};

/// A buffer the checklist writes to.
#[derive(Clone, Default)]
pub struct Shared(Arc<Mutex<Vec<u8>>>);

impl io::Write for Shared {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Shared {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
    pub fn clear(&self) {
        self.0.lock().unwrap().clear();
    }
}

/// A directory of its own for one test, removed with it.
pub struct TestDir(PathBuf);

static NEXT: AtomicU32 = AtomicU32::new(0);

impl TestDir {
    pub fn new() -> TestDir {
        let dir = std::env::temp_dir().join(format!(
            "pyo-server-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TestDir(dir)
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn out(ok: bool, stdout: &str) -> Out {
    Out {
        ok,
        stdout: stdout.as_bytes().to_vec(),
        stderr: Vec::new(),
    }
}

pub fn said(ok: bool, stdout: &str, stderr: &str) -> Out {
    Out {
        ok,
        stdout: stdout.as_bytes().to_vec(),
        stderr: stderr.as_bytes().to_vec(),
    }
}

type Answer = Box<dyn Fn(&[&str]) -> Out>;

/// Tools: each answer is for the calls whose arguments start with its
/// words. The newest answer for the longest start wins. Anything else
/// succeeds and says nothing.
#[derive(Default)]
pub struct Tools {
    answers: RefCell<Vec<(String, Answer)>>,
    pub calls: RefCell<Vec<String>>,
    pub envs: RefCell<Vec<String>>,
    /// The tools on PATH. Shared, so an answer can install one.
    pub have: Rc<RefCell<BTreeSet<String>>>,
}

impl Tools {
    pub fn on(&self, start: &str, f: impl Fn(&[&str]) -> Out + 'static) {
        self.answers.borrow_mut().push((start.to_owned(), Box::new(f)));
    }

    pub fn says(&self, start: &str, ok: bool, stdout: &str) {
        let stdout = stdout.to_owned();
        self.on(start, move |_| out(ok, &stdout));
    }

    pub fn give(&self, tools: &[&str]) {
        self.have
            .borrow_mut()
            .extend(tools.iter().map(|t| (*t).to_owned()));
    }

    pub fn take(&self, tool: &str) {
        self.have.borrow_mut().remove(tool);
    }

    pub fn log(&self) -> String {
        self.calls.borrow().join("\n")
    }

    pub fn ran(&self, start: &str) -> bool {
        self.calls.borrow().iter().any(|c| c.starts_with(start))
    }

    pub fn clear(&self) {
        self.calls.borrow_mut().clear();
    }
}

impl Runner for Tools {
    fn run(&self, argv: &[&str], env: &[(&str, &str)]) -> io::Result<Out> {
        let line = argv.join(" ");
        self.calls.borrow_mut().push(line.clone());
        for (k, v) in env {
            self.envs.borrow_mut().push(format!("{k}={v}"));
        }
        let answers = self.answers.borrow();
        let best = answers
            .iter()
            .enumerate()
            .filter(|(_, (start, _))| line == *start || line.starts_with(&format!("{start} ")))
            .max_by_key(|(i, (start, _))| (start.len(), *i));
        Ok(match best {
            Some((_, (_, f))) => f(argv),
            None => out(true, ""),
        })
    }

    fn has(&self, tool: &str) -> bool {
        self.have.borrow().contains(tool)
    }
}

/// Downloads: an answer by address, or a failure.
#[derive(Default)]
pub struct Web {
    pub pages: RefCell<HashMap<String, Result<Vec<u8>, String>>>,
    pub asked: RefCell<Vec<String>>,
    /// What each download was given: its token, Accept header and
    /// --resolve, or its --connect-to.
    pub headers: RefCell<Vec<String>>,
}

impl Web {
    pub fn page(&self, url: &str, body: impl Into<Vec<u8>>) {
        self.pages.borrow_mut().insert(url.to_owned(), Ok(body.into()));
    }
    pub fn fails(&self, url: &str) {
        self.pages
            .borrow_mut()
            .insert(url.to_owned(), Err("curl: (6) Could not resolve host".into()));
    }
    pub fn log(&self) -> String {
        self.asked.borrow().join("\n")
    }
}

impl Transport for Web {
    fn get(&self, get: &Get, to: Option<&Path>) -> Result<Vec<u8>, String> {
        self.asked.borrow_mut().push(get.url.to_owned());
        self.headers.borrow_mut().push(format!(
            "{} {} {}",
            get.bearer.unwrap_or("-"),
            get.accept.unwrap_or("-"),
            get.resolve.or(get.connect_to).unwrap_or("-")
        ));
        let body = self
            .pages
            .borrow()
            .get(get.url)
            .cloned()
            .unwrap_or_else(|| Err(format!("curl: (22) 404 for {}", get.url)))?;
        match to {
            Some(path) => {
                std::fs::write(path, &body).map_err(|e| e.to_string())?;
                Ok(Vec::new())
            }
            None => Ok(body),
        }
    }
}

#[derive(Default)]
pub struct FakeClock(pub RefCell<i64>);

impl Clock for FakeClock {
    fn now(&self) -> i64 {
        *self.0.borrow()
    }
    fn sleep(&self, time: Duration) {
        *self.0.borrow_mut() += time.as_secs() as i64;
    }
}

/// Says yes to a signature, or no.
#[derive(Default)]
pub struct Seal {
    pub refuse: RefCell<bool>,
    pub asked: RefCell<Vec<String>>,
}

impl Signed for Seal {
    fn release(&self, _: &[u8], _: &[u8], version: &Version) -> Result<(), String> {
        self.asked.borrow_mut().push(format!("release {version}"));
        if *self.refuse.borrow() {
            Err("none of the expected identities matched".into())
        } else {
            Ok(())
        }
    }
    fn dev(&self, _: &[u8], _: &[u8]) -> Result<(), String> {
        self.asked.borrow_mut().push("dev".into());
        if *self.refuse.borrow() {
            Err("none of the expected identities matched".into())
        } else {
            Ok(())
        }
    }
}

#[derive(Default)]
pub struct Hand(pub RefCell<Vec<String>>);

impl Handover for Hand {
    fn exec(&self, program: &Path, args: &[&str]) -> io::Result<()> {
        self.0
            .borrow_mut()
            .push(format!("{} {}", program.display(), args.join(" ")));
        Ok(())
    }
}

/// Everything a test's machine has.
pub struct Kit {
    pub dir: TestDir,
    pub tools: Tools,
    pub web: Web,
    pub clock: FakeClock,
    pub seal: Seal,
    pub hand: Hand,
    pub ui: Ui,
    pub out: Shared,
    pub log: Log,
    pub build: Build,
    pub arch: &'static str,
    pub root_user: bool,
}

pub fn v(s: &str) -> Version {
    Version::parse(s).unwrap()
}

impl Kit {
    pub fn new() -> Kit {
        let out = Shared::default();
        let dir = TestDir::new();
        // What every Linux server has.
        std::fs::create_dir_all(dir.path().join("usr/local/bin")).unwrap();
        Kit {
            dir,
            tools: Tools::default(),
            web: Web::default(),
            clock: FakeClock(RefCell::new(1_795_000_000)),
            seal: Seal::default(),
            hand: Hand::default(),
            ui: Ui::new(false, false, sink(out.clone()), sink(out.clone())),
            out,
            log: Log::memory(),
            build: Build::Release(v("0.53.0")),
            arch: "x86_64",
            root_user: true,
        }
    }

    pub fn root(&self) -> &Path {
        self.dir.path()
    }

    /// A path on the machine.
    pub fn at(&self, absolute: &str) -> PathBuf {
        self.root().join(absolute.trim_start_matches('/'))
    }

    pub fn write(&self, absolute: &str, text: impl AsRef<[u8]>) {
        let p = self.at(absolute);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    pub fn read(&self, absolute: &str) -> String {
        std::fs::read_to_string(self.at(absolute)).unwrap_or_default()
    }

    pub fn ctx(&self) -> Ctx<'_> {
        Ctx {
            root: self.root().to_owned(),
            runner: &self.tools,
            http: &self.web,
            clock: &self.clock,
            signed: &self.seal,
            handover: &self.hand,
            ui: &self.ui,
            log: &self.log,
            arch: self.arch,
            build: self.build.clone(),
            exe: self.at("/usr/local/bin/pyo-server"),
            releases: crate::release::GITHUB_RELEASES.to_owned(),
            root_user: self.root_user,
        }
    }

    /// What the checklist and the errors said.
    pub fn said(&self) -> String {
        self.out.text()
    }
}
