//! Reads a call's arguments the way the published schemas describe them. The first
//! problem is reported with its path; unknown names are refused, so a misspelled one
//! never goes unnoticed.

use serde_json::{Map, Value};

use crate::js;

/// An object of arguments at `path` (empty for the top level). A `null` reads as not given.
pub struct Args<'a> {
    map: &'a Map<String, Value>,
    path: String,
}

impl<'a> Args<'a> {
    pub fn new(map: &'a Map<String, Value>) -> Self {
        Args {
            map,
            path: String::new(),
        }
    }

    pub fn at(map: &'a Map<String, Value>, path: String) -> Self {
        Args { map, path }
    }

    pub fn name(&self, key: &str) -> String {
        if self.path.is_empty() {
            key.to_string()
        } else {
            format!("{}.{key}", self.path)
        }
    }

    pub fn get(&self, key: &str) -> Option<&'a Value> {
        self.map.get(key).filter(|v| !v.is_null())
    }

    /// Refuses names outside `known`.
    pub fn only(&self, known: &[&str]) -> Result<(), String> {
        match self.map.keys().find(|k| !known.contains(&k.as_str())) {
            None => Ok(()),
            Some(key) => {
                let list = if known.is_empty() {
                    "none".to_string()
                } else {
                    known.join(", ")
                };
                Err(format!(
                    "{}: unknown argument (known: {list})",
                    self.name(key)
                ))
            }
        }
    }

    pub fn required(&self, key: &str) -> Result<&'a Value, String> {
        self.get(key)
            .ok_or_else(|| format!("{}: required", self.name(key)))
    }

    pub fn number(&self, key: &str) -> Result<Option<f64>, String> {
        match self.get(key) {
            None => Ok(None),
            Some(v) => v
                .as_f64()
                .map(Some)
                .ok_or_else(|| format!("{}: expected a number", self.name(key))),
        }
    }

    /// A whole number from `min` to `max`.
    pub fn integer(&self, key: &str, min: f64, max: f64) -> Result<Option<f64>, String> {
        let Some(n) = self.number(key)? else {
            return Ok(None);
        };
        let at = self.name(key);
        if n.fract() != 0.0 {
            return Err(format!("{at}: expected a whole number"));
        }
        if n < min {
            return Err(format!("{at}: must be at least {}", js::num(min)));
        }
        if n > max {
            return Err(format!("{at}: must be at most {}", js::num(max)));
        }
        Ok(Some(n))
    }

    pub fn string(&self, key: &str) -> Result<Option<&'a str>, String> {
        match self.get(key) {
            None => Ok(None),
            Some(v) => v
                .as_str()
                .map(Some)
                .ok_or_else(|| format!("{}: expected a string", self.name(key))),
        }
    }

    pub fn required_string(&self, key: &str) -> Result<&'a str, String> {
        self.required(key)?;
        Ok(self.string(key)?.unwrap_or_default())
    }

    pub fn boolean(&self, key: &str) -> Result<Option<bool>, String> {
        match self.get(key) {
            None => Ok(None),
            Some(v) => v
                .as_bool()
                .map(Some)
                .ok_or_else(|| format!("{}: expected true or false", self.name(key))),
        }
    }

    /// One of `allowed`.
    pub fn choice(
        &self,
        key: &str,
        allowed: &[&'static str],
    ) -> Result<Option<&'static str>, String> {
        let Some(text) = self.string(key)? else {
            return Ok(None);
        };
        allowed
            .iter()
            .find(|a| **a == text)
            .map(|a| Some(*a))
            .ok_or_else(|| format!("{}: expected one of {}", self.name(key), allowed.join(", ")))
    }
}
