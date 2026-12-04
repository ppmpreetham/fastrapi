//! Argument errors with the messages that Python gives for a function with a signature.

use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;

/// Raises the `TypeError` Python gives when `callable` receives `given` positional arguments
/// and `keywords` keyword-only arguments, but takes `required` to `most` positional
/// arguments. Like Python, the counts include `self`.
pub fn ensure_positional_count(
    callable: &str,
    (required, most): (usize, usize),
    given: usize,
    keywords: usize,
) -> PyResult<()> {
    if given <= most {
        return Ok(());
    }
    Err(too_many_positionals(
        callable,
        (required, most),
        given,
        keywords,
    ))
}

#[cold]
fn too_many_positionals(
    callable: &str,
    (required, most): (usize, usize),
    given: usize,
    keywords: usize,
) -> PyErr {
    let plural = |count: usize| if count == 1 { "" } else { "s" };
    let takes = if required == most {
        most.to_string()
    } else {
        format!("from {required} to {most}")
    };
    let given = match keywords {
        0 => format!("{given} were"),
        _ => format!(
            "{given} positional argument{} (and {keywords} keyword-only argument{}) were",
            plural(given),
            plural(keywords)
        ),
    };
    PyTypeError::new_err(format!(
        "{callable}() takes {takes} positional argument{} but {given} given",
        plural(most)
    ))
}
