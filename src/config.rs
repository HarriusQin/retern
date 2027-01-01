//! Prefer ReTern settings without changing the environment of child processes.
use std::{env, ffi::OsString};

pub fn var_os(key: &str) -> Option<OsString> {
    env::var_os(format!("RETERN_{key}")).or_else(|| env::var_os(format!("TERN_{key}")))
}

pub fn var(key: &str) -> Result<String, env::VarError> {
    var_os(key)
        .ok_or(env::VarError::NotPresent)?
        .into_string()
        .map_err(env::VarError::NotUnicode)
}
