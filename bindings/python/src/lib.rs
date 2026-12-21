//! Python binding of the Rust engine.
//!
//! `run(job, session=None)` takes the job of `contract::run_job` as JSON
//! text and returns the response as JSON text. `session` is a Python object
//! with the methods `query(sql, parameters_json) -> rows_json`,
//! `batch(sql)` and `in_transaction() -> bool`: the engine runs every
//! statement on the connection of the caller through it.

use asqueel_migration::contract::{run_job, CONTRACT};
use asqueel_migration::session::{Session, SESSION_CONTRACT};
use asqueel_migration::{Error, Result, SharedSession};
use pyo3::prelude::*;
use serde_json::Value;
use std::cell::RefCell;
use std::rc::Rc;

/// The session object of the Python caller.
struct PySession {
    session: Py<PyAny>,
}

impl PySession {
    /// Call a method of the session; a Python error becomes the error text of the driver.
    fn call<'py>(
        &self,
        py: Python<'py>,
        name: &str,
        args: impl pyo3::call::PyCallArgs<'py>,
    ) -> Result<Bound<'py, PyAny>> {
        self.session
            .bind(py)
            .call_method1(name, args)
            .map_err(|error| Error::SqlMigrationError(error.value(py).to_string()))
    }
}

impl Session for PySession {
    fn query(&mut self, sql: &str, parameters: &[Value]) -> Result<Vec<Vec<Value>>> {
        Python::attach(|py| {
            let parameters = Value::Array(parameters.to_vec()).to_string();
            let rows = self.call(py, "query", (sql, parameters))?;
            let text: String = rows
                .extract()
                .map_err(|error: PyErr| Error::SqlMigrationError(error.to_string()))?;
            Ok(serde_json::from_str(&text)?)
        })
    }

    fn batch(&mut self, sql: &str) -> Result<()> {
        Python::attach(|py| self.call(py, "batch", (sql,)).map(|_| ()))
    }

    fn in_transaction(&mut self) -> Result<bool> {
        Python::attach(|py| {
            self.call(py, "in_transaction", ())?
                .is_truthy()
                .map_err(|error| Error::SqlMigrationError(error.to_string()))
        })
    }
}

/// Run one job and return the response, both as JSON text.
#[pyfunction]
#[pyo3(signature = (job, session=None))]
fn run(py: Python<'_>, job: &str, session: Option<Py<PyAny>>) -> PyResult<String> {
    let job: Value = serde_json::from_str(job)
        .map_err(|error| pyo3::exceptions::PyValueError::new_err(error.to_string()))?;
    // Other Python threads run while the engine works; a session call takes
    // the interpreter again for the time of the call.
    Ok(py.detach(move || {
        let session = session
            .map(|session| -> SharedSession { Rc::new(RefCell::new(PySession { session })) });
        run_job(&job, session).to_string()
    }))
}

#[pymodule]
fn _engine(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_function(wrap_pyfunction!(run, module)?)?;
    module.add("__version__", env!("CARGO_PKG_VERSION"))?;
    module.add("CONTRACT", CONTRACT)?;
    module.add("SESSION_CONTRACT", SESSION_CONTRACT)?;
    Ok(())
}
