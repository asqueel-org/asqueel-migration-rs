//! Node.js binding of the Rust engine.
//!
//! - `runJob(job)`: the job of `contract::run_job` as JSON text; the engine
//!   opens its own connections. It runs on a worker thread and returns a
//!   promise of the response as JSON text.
//! - `MigrationRun`: the same job on the connection of the caller, with the
//!   step protocol of `session::StepSession`. The engine runs on its own
//!   thread; `next(reply)` sends the reply of the caller and returns the
//!   next step. The first call is `next(null)`. The last step is
//!   `{"step": "result", "response": ...}`. A caller driver with promises
//!   answers each step between two calls.

use asqueel_migration::contract::run_job;
use asqueel_migration::session::ChannelSession;
use asqueel_migration::SharedSession;
use napi::bindgen_prelude::*;
use napi_derive::napi;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;

/// The version of the engine.
#[napi]
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The exchange contract (`asqueel_migration::contract::CONTRACT`).
#[napi]
pub const CONTRACT: &str = "asqueel-migration/1";

/// The value encoding of caller sessions (`asqueel_migration::session::SESSION_CONTRACT`).
#[napi]
pub const SESSION_CONTRACT: &str = "asqueel-migration-session/1";

// The binding repeats the two names as literals for napi; the build fails
// when they differ from the engine.
const _: () = {
    assert!(const_str_eq(
        CONTRACT,
        asqueel_migration::contract::CONTRACT
    ));
    assert!(const_str_eq(
        SESSION_CONTRACT,
        asqueel_migration::session::SESSION_CONTRACT
    ));
};

const fn const_str_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut index = 0;
    while index < a.len() {
        if a[index] != b[index] {
            return false;
        }
        index += 1;
    }
    true
}

fn parse(job: &str) -> Result<Value> {
    serde_json::from_str(job).map_err(|error| Error::new(Status::InvalidArg, error.to_string()))
}

pub struct RunTask {
    job: Value,
}

impl Task for RunTask {
    type Output = String;
    type JsValue = String;

    fn compute(&mut self) -> Result<Self::Output> {
        Ok(run_job(&self.job, None).to_string())
    }

    fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
        Ok(output)
    }
}

/// Run one job on connections that the engine opens; resolve the response.
#[napi(js_name = "runJob")]
pub fn run_job_async(job: String) -> Result<AsyncTask<RunTask>> {
    Ok(AsyncTask::new(RunTask { job: parse(&job)? }))
}

/// One job on the connection of the caller (see the module documentation).
#[napi]
pub struct MigrationRun {
    replies: Option<mpsc::Sender<Value>>,
    steps: mpsc::Receiver<Value>,
    started: bool,
    finished: bool,
}

#[napi]
impl MigrationRun {
    #[napi(constructor)]
    pub fn new(job: String) -> Result<Self> {
        let job = parse(&job)?;
        let (steps_sender, steps) = mpsc::channel::<Value>();
        let (replies, replies_receiver) = mpsc::channel::<Value>();
        std::thread::spawn(move || {
            let result_sender = steps_sender.clone();
            let session: SharedSession = Rc::new(RefCell::new(ChannelSession::new(
                steps_sender,
                replies_receiver,
            )));
            let response = run_job(&job, Some(session));
            let _ = result_sender.send(json!({"step": "result", "response": response}));
        });
        Ok(MigrationRun {
            replies: Some(replies),
            steps,
            started: false,
            finished: false,
        })
    }

    /// Send the reply to the last step (`null` for the first call) and return the next step.
    #[napi]
    pub fn next(&mut self, reply: Option<String>) -> Result<String> {
        if self.finished {
            return Err(Error::new(
                Status::GenericFailure,
                "the migration run is finished",
            ));
        }
        match (self.started, reply) {
            (false, None) => self.started = true,
            (false, Some(_)) => {
                return Err(Error::new(
                    Status::InvalidArg,
                    "the first call is next(null)",
                ));
            }
            (true, None) => {
                return Err(Error::new(Status::InvalidArg, "a step needs a reply"));
            }
            (true, Some(reply)) => {
                let reply = parse(&reply)?;
                if let Some(replies) = &self.replies {
                    replies
                        .send(reply)
                        .map_err(|_| Error::new(Status::GenericFailure, "the engine stopped"))?;
                }
            }
        }
        let step = self
            .steps
            .recv()
            .map_err(|_| Error::new(Status::GenericFailure, "the engine stopped"))?;
        if step["step"] == "result" {
            self.finished = true;
            self.replies = None;
        }
        Ok(step.to_string())
    }
}
