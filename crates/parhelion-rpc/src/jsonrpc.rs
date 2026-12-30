//! JSON-RPC 2.0 messages, as the specification defines them:
//! <https://www.jsonrpc.org/specification>.

use serde::Serialize;
use serde_json::Value;

/// Invalid JSON was received.
pub const PARSE_ERROR: i64 = -32700;
/// The JSON sent is not a valid request object.
pub const INVALID_REQUEST: i64 = -32600;
/// The method does not exist.
pub const METHOD_NOT_FOUND: i64 = -32601;
/// Invalid method parameters.
pub const INVALID_PARAMS: i64 = -32602;
/// Internal JSON-RPC error.
pub const INTERNAL_ERROR: i64 = -32603;
/// The fork's own RPC provider failed: limited requests, timed out, could not be reached. In the
/// range JSON-RPC leaves to implementations for server errors.
pub const PROVIDER_ERROR: i64 = -32000;

/// The `error` member of a response.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn parse_error(detail: impl std::fmt::Display) -> Self {
        Self::new(PARSE_ERROR, format!("parse error: {detail}"))
    }

    pub fn invalid_request(detail: impl std::fmt::Display) -> Self {
        Self::new(INVALID_REQUEST, format!("invalid request: {detail}"))
    }

    // Method-level errors are worded as Stellar RPC words them: a fixed message with the details
    // in `data` when the request cannot be decoded, the method's own message otherwise.

    pub fn method_not_found(method: &str) -> Self {
        Self::with_data(METHOD_NOT_FOUND, "method not found", method)
    }

    /// `params` that do not decode into what the method takes.
    pub fn undecodable_params(detail: impl std::fmt::Display) -> Self {
        Self::with_data(INVALID_PARAMS, "invalid parameters", detail.to_string())
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(INVALID_PARAMS, message)
    }

    /// `message` is the provider failure as [`parhelion_state::rpc::Error::provider_message`]
    /// words it, the same line the CLI prints.
    pub fn provider(message: String) -> Self {
        Self::new(PROVIDER_ERROR, message)
    }

    pub fn internal(message: impl std::fmt::Display) -> Self {
        Self::new(INTERNAL_ERROR, message.to_string())
    }

    fn with_data(code: i64, message: &str, data: impl Into<String>) -> Self {
        Self {
            data: Some(Value::String(data.into())),
            ..Self::new(code, message)
        }
    }
}

/// A response: `result` on success, `error` on failure, never both.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct Response {
    jsonrpc: &'static str,
    /// The request's `id`, or `null` when it could not be read.
    id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<RpcError>,
}

impl Response {
    pub(crate) fn new(id: Value, outcome: Result<Value, RpcError>) -> Self {
        let (result, error) = match outcome {
            Ok(result) => (Some(result), None),
            Err(error) => (None, Some(error)),
        };
        Self {
            jsonrpc: "2.0",
            id,
            result,
            error,
        }
    }

    pub(crate) fn error(id: Value, error: RpcError) -> Self {
        Self::new(id, Err(error))
    }
}

/// One request of a body: a valid call, or the error response for an invalid one. The response is
/// boxed because it is much larger than a call.
pub(crate) type Parsed = Result<Call, Box<Response>>;

/// A request that passed validation.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Call {
    /// `None` for a notification: a request without an `id`, which gets no response.
    pub(crate) id: Option<Value>,
    pub(crate) method: String,
    /// An object or an array, if the request had any.
    pub(crate) params: Option<Value>,
}

impl Call {
    /// Validates one request object. A request that is not valid gets an error response right
    /// away, carrying its `id` when that could be read.
    fn from_value(value: Value) -> Parsed {
        let Value::Object(mut request) = value else {
            return Err(Box::new(Response::error(
                Value::Null,
                RpcError::invalid_request("expected an object"),
            )));
        };
        let id = request.remove("id");
        if let Some(id) = &id {
            if !matches!(id, Value::String(_) | Value::Number(_) | Value::Null) {
                return Err(Box::new(Response::error(
                    Value::Null,
                    RpcError::invalid_request("id must be a string, a number or null"),
                )));
            }
        }
        let fail = |detail: &str| {
            Box::new(Response::error(
                id.clone().unwrap_or(Value::Null),
                RpcError::invalid_request(detail),
            ))
        };

        if request.get("jsonrpc") != Some(&Value::from("2.0")) {
            return Err(fail("jsonrpc must be \"2.0\""));
        }
        let method = match request.remove("method") {
            Some(Value::String(method)) => method,
            _ => return Err(fail("method must be a string")),
        };
        // Clients send `"params": null` for methods without params, the JavaScript SDK among
        // them, and Stellar RPC accepts it, so null counts as absent.
        let params = match request.remove("params") {
            None | Some(Value::Null) => None,
            Some(params @ (Value::Object(_) | Value::Array(_))) => Some(params),
            Some(_) => return Err(fail("params must be an object or an array")),
        };
        Ok(Self { id, method, params })
    }
}

/// What an HTTP request body holds.
#[derive(Debug, PartialEq)]
pub(crate) enum Body {
    Single(Parsed),
    /// At least one element.
    Batch(Vec<Parsed>),
    /// Not JSON, or an empty batch: answered with one error response.
    Invalid(Response),
}

pub(crate) fn parse(body: &[u8]) -> Body {
    let value: Value = match serde_json::from_slice(body) {
        Ok(value) => value,
        Err(error) => {
            return Body::Invalid(Response::error(Value::Null, RpcError::parse_error(error)))
        }
    };
    match value {
        Value::Array(requests) if requests.is_empty() => Body::Invalid(Response::error(
            Value::Null,
            RpcError::invalid_request("empty batch"),
        )),
        Value::Array(requests) => Body::Batch(requests.into_iter().map(Call::from_value).collect()),
        request => Body::Single(Call::from_value(request)),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn single(body: &str) -> Parsed {
        match parse(body.as_bytes()) {
            Body::Single(call) => call,
            other => panic!("expected a single request, got {other:?}"),
        }
    }

    fn error_code(response: &Response) -> i64 {
        response.error.as_ref().expect("an error response").code
    }

    #[test]
    fn reads_a_request() {
        let call = single(r#"{"jsonrpc":"2.0","id":1,"method":"getHealth","params":{"a":1}}"#);
        assert_eq!(
            call.unwrap(),
            Call {
                id: Some(json!(1)),
                method: "getHealth".into(),
                params: Some(json!({"a": 1})),
            }
        );
    }

    #[test]
    fn a_request_without_id_is_a_notification() {
        let call = single(r#"{"jsonrpc":"2.0","method":"getHealth"}"#).unwrap();
        assert_eq!(call.id, None);
        assert_eq!(call.params, None);
    }

    #[test]
    fn null_params_count_as_absent() {
        let call = single(r#"{"jsonrpc":"2.0","id":1,"method":"getHealth","params":null}"#);
        assert_eq!(call.unwrap().params, None);
    }

    #[test]
    fn keeps_string_and_null_ids() {
        assert_eq!(
            single(r#"{"jsonrpc":"2.0","id":"a","method":"m"}"#)
                .unwrap()
                .id,
            Some(json!("a"))
        );
        assert_eq!(
            single(r#"{"jsonrpc":"2.0","id":null,"method":"m"}"#)
                .unwrap()
                .id,
            Some(Value::Null)
        );
    }

    #[test]
    fn malformed_json_is_a_parse_error() {
        let Body::Invalid(response) = parse(b"{oops") else {
            panic!("expected an invalid body");
        };
        assert_eq!(error_code(&response), PARSE_ERROR);
        assert_eq!(response.id, Value::Null);
    }

    #[test]
    fn an_empty_batch_is_one_invalid_request() {
        let Body::Invalid(response) = parse(b"[]") else {
            panic!("expected an invalid body");
        };
        assert_eq!(error_code(&response), INVALID_REQUEST);
    }

    #[test]
    fn rejects_invalid_requests_keeping_the_id() {
        for body in [
            r#"{"jsonrpc":"1.0","id":3,"method":"m"}"#,
            r#"{"id":3,"method":"m"}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":5}"#,
            r#"{"jsonrpc":"2.0","id":3}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"m","params":"x"}"#,
        ] {
            let response = single(body).unwrap_err();
            assert_eq!(error_code(&response), INVALID_REQUEST, "{body}");
            assert_eq!(response.id, json!(3), "{body}");
        }
    }

    #[test]
    fn rejects_a_request_that_is_not_an_object_or_has_a_bad_id() {
        for body in ["1", r#"{"jsonrpc":"2.0","id":[1],"method":"m"}"#] {
            let response = single(body).unwrap_err();
            assert_eq!(error_code(&response), INVALID_REQUEST, "{body}");
            assert_eq!(response.id, Value::Null, "{body}");
        }
    }

    #[test]
    fn reads_each_element_of_a_batch() {
        let Body::Batch(calls) = parse(br#"[{"jsonrpc":"2.0","id":1,"method":"m"}, 7]"#) else {
            panic!("expected a batch");
        };
        assert_eq!(calls.len(), 2);
        assert!(calls[0].is_ok());
        assert!(calls[1].is_err());
    }

    #[test]
    fn a_response_has_result_or_error_never_both() {
        let ok = serde_json::to_value(Response::new(json!(1), Ok(json!({"status": "healthy"}))));
        assert_eq!(
            ok.unwrap(),
            json!({"jsonrpc": "2.0", "id": 1, "result": {"status": "healthy"}})
        );

        let error =
            serde_json::to_value(Response::error(json!("a"), RpcError::method_not_found("x")));
        assert_eq!(
            error.unwrap(),
            json!({
                "jsonrpc": "2.0",
                "id": "a",
                "error": {"code": METHOD_NOT_FOUND, "message": "method not found", "data": "x"},
            })
        );
    }

    #[test]
    fn a_null_result_is_still_sent() {
        let value = serde_json::to_value(Response::new(json!(1), Ok(Value::Null))).unwrap();
        assert_eq!(value, json!({"jsonrpc": "2.0", "id": 1, "result": null}));
    }
}
