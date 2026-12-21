//! The step protocol on stdin and stdout: the engine runs on the connection
//! of the caller process.
//!
//! The first line on stdin is the job: `backend` (`sqlite` or `postgres`),
//! `connection` (the connection parameters, for the database name),
//! `application_schemas` and `request`, a request of the contract
//! `asqueel-migration/1`. Then the engine writes one step per line and
//! reads one reply per line, as `asqueel_migration::session::StepSession`
//! documents. The last line is `{"step": "result", "response": ...}`.

use asqueel_migration::contract::{error_response, handle};
use asqueel_migration::session::StepSession;
use asqueel_migration::{database_for_session, SharedSession};
use serde_json::Value;
use std::cell::RefCell;
use std::io::BufRead;
use std::rc::Rc;

fn main() {
    let stdin = std::io::stdin();
    let mut input = stdin.lock();
    let mut line = String::new();
    input.read_line(&mut line).expect("read the job");
    let job: Value = serde_json::from_str(&line).expect("the job is JSON");
    let schemas = job["application_schemas"].as_array().map(|items| {
        items
            .iter()
            .map(|item| item.as_str().unwrap_or_default().to_string())
            .collect()
    });
    let step = Rc::new(RefCell::new(StepSession::new(input, std::io::stdout())));
    let session: SharedSession = step.clone();
    let response = match database_for_session(
        job["backend"].as_str().unwrap_or_default(),
        job["connection"].as_object().cloned().unwrap_or_default(),
        schemas,
        None,
        None,
        session,
    ) {
        Ok(mut database) => handle(&mut *database, &job["request"]),
        Err(error) => error_response(&error),
    };
    step.borrow_mut()
        .finish(&response)
        .expect("write the result");
}
