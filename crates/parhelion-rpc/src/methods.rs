//! The method table: which function answers which RPC method.

use std::collections::HashMap;

use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::RpcError;

/// Answers one RPC method. Runs on the worker thread with exclusive access to its state `S`
/// (the fork, in production), so it may block and may change the state.
///
/// `params` is the request's `params` member as sent: an object, an array, or `None`.
pub type Handler<S> = fn(&mut S, Option<Value>) -> Result<Value, RpcError>;

/// The RPC methods a server answers. A method that is not registered gets `-32601`.
pub struct Methods<S> {
    handlers: HashMap<&'static str, Handler<S>>,
}

impl<S> Methods<S> {
    pub fn new() -> Self {
        Self {
            handlers: HashMap::new(),
        }
    }

    /// Registers `handler` for `method`.
    ///
    /// # Panics
    ///
    /// If `method` is already registered: two handlers for one name is a programming error.
    pub fn register(&mut self, method: &'static str, handler: Handler<S>) -> &mut Self {
        let previous = self.handlers.insert(method, handler);
        assert!(previous.is_none(), "RPC method {method} registered twice");
        self
    }

    /// Registered method names, sorted.
    pub fn names(&self) -> Vec<&'static str> {
        let mut names: Vec<_> = self.handlers.keys().copied().collect();
        names.sort_unstable();
        names
    }

    pub(crate) fn call(
        &self,
        state: &mut S,
        method: &str,
        params: Option<Value>,
    ) -> Result<Value, RpcError> {
        let handler = self
            .handlers
            .get(method)
            .ok_or_else(|| RpcError::method_not_found(method))?;
        handler(state, params)
    }
}

impl<S> Default for Methods<S> {
    fn default() -> Self {
        Self::new()
    }
}

/// Decodes a method's `params` into its parameter type. Missing `params` decode as an empty
/// object, so a type whose fields are all optional accepts them. Params go by name, as on Stellar
/// RPC: an array, or anything that does not decode, is `-32602`.
pub fn params<T: DeserializeOwned>(params: Option<Value>) -> Result<T, RpcError> {
    let params = match params {
        None => Value::Object(Map::new()),
        Some(Value::Array(_)) => {
            return Err(RpcError::undecodable_params(
                "params must be an object of named parameters, not an array",
            ))
        }
        Some(params) => params,
    };
    serde_json::from_value(params).map_err(RpcError::undecodable_params)
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;
    use serde_json::json;

    use super::*;
    use crate::jsonrpc::{INVALID_PARAMS, METHOD_NOT_FOUND};

    #[test]
    fn calls_the_registered_handler_with_the_state() {
        let mut methods = Methods::<u32>::new();
        methods.register("bump", |count, _| {
            *count += 1;
            Ok(json!(*count))
        });
        let mut count = 0;

        assert_eq!(methods.call(&mut count, "bump", None), Ok(json!(1)));
        assert_eq!(count, 1);
    }

    #[test]
    fn an_unknown_method_is_not_found() {
        let methods = Methods::<()>::new();
        let error = methods.call(&mut (), "nope", None).unwrap_err();
        assert_eq!(error.code, METHOD_NOT_FOUND);
        assert_eq!(error.message, "method not found");
        assert_eq!(error.data, Some(json!("nope")));
    }

    #[test]
    #[should_panic(expected = "registered twice")]
    fn registering_a_method_twice_panics() {
        let mut methods = Methods::<()>::new();
        methods.register("m", |_, _| Ok(Value::Null));
        methods.register("m", |_, _| Ok(Value::Null));
    }

    #[test]
    fn lists_names_sorted() {
        let mut methods = Methods::<()>::new();
        methods
            .register("b", |_, _| Ok(Value::Null))
            .register("a", |_, _| Ok(Value::Null));
        assert_eq!(methods.names(), ["a", "b"]);
    }

    #[derive(Debug, Deserialize, PartialEq)]
    struct Limit {
        limit: Option<u32>,
    }

    #[test]
    fn decodes_params_and_treats_missing_params_as_empty() {
        assert_eq!(
            params::<Limit>(Some(json!({"limit": 5}))),
            Ok(Limit { limit: Some(5) })
        );
        assert_eq!(params::<Limit>(None), Ok(Limit { limit: None }));
    }

    #[test]
    fn a_params_mismatch_is_invalid_params() {
        let error = params::<Limit>(Some(json!({"limit": "five"}))).unwrap_err();
        assert_eq!(error.code, INVALID_PARAMS);
        assert_eq!(error.message, "invalid parameters");
        assert!(error.data.is_some());
    }

    #[test]
    fn positional_params_are_refused() {
        for raw in [json!([]), json!([5])] {
            let error = params::<Limit>(Some(raw)).unwrap_err();
            assert_eq!(error.code, INVALID_PARAMS);
        }
    }
}
