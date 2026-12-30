use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::Serialize;

use super::jsonrpc::{Request, Response};
use super::{Error, Result};

/// Public RPC providers drop connections now and then; one retry rides over that.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// JSON-RPC client for a remote Stellar RPC server.
///
/// Each RPC method is implemented in its own file in this module.
#[derive(Debug, Clone)]
pub struct RpcClient {
    http: reqwest::Client,
    url: String,
}

impl RpcClient {
    pub fn new(url: impl Into<String>) -> Self {
        Self::with_timeout(url, REQUEST_TIMEOUT)
    }

    fn with_timeout(url: impl Into<String>, timeout: Duration) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(timeout)
            .build()
            .expect("reqwest client with timeouts");
        Self {
            http,
            url: url.into(),
        }
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// Every method is a read, so a request that could not be sent or answered is retried once.
    pub(super) async fn call<P, R>(&self, method: &'static str, params: P) -> Result<R>
    where
        P: Serialize,
        R: DeserializeOwned,
    {
        let request = Request {
            jsonrpc: "2.0",
            // One request per HTTP call, so the id never needs to tell responses apart.
            id: 1,
            method,
            params,
        };
        let response: Response<R> = match self.post(&request).await {
            Err(error) if error.is_connect() || error.is_timeout() => self.post(&request).await,
            first => first,
        }
        .map_err(|source| Error::Http {
            method,
            url: self.url.clone(),
            source,
        })?;

        match (response.result, response.error) {
            (_, Some(error)) => Err(Error::Rpc {
                method,
                code: error.code,
                message: error.message,
            }),
            (Some(result), None) => Ok(result),
            (None, None) => Err(Error::InvalidResponse {
                method,
                reason: "neither `result` nor `error` is present".into(),
            }),
        }
    }

    async fn post<P: Serialize, R: DeserializeOwned>(
        &self,
        request: &Request<P>,
    ) -> reqwest::Result<Response<R>> {
        self.http
            .post(&self.url)
            .json(request)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::rpc::ProviderFailure;
    use crate::test_utils::server_returning;

    #[tokio::test]
    async fn surfaces_json_rpc_errors() {
        let server = server_returning(json!({
            "jsonrpc": "2.0", "id": 1,
            "error": {"code": -32602, "message": "invalid key"},
        }))
        .await;

        let error = RpcClient::new(server.uri())
            .call::<_, serde_json::Value>("anyMethod", json!({}))
            .await
            .unwrap_err();

        assert!(matches!(error, Error::Rpc { code: -32602, .. }), "{error}");
    }

    async fn failing_call(client: RpcClient) -> Error {
        client
            .call::<_, serde_json::Value>("anyMethod", json!({}))
            .await
            .unwrap_err()
    }

    async fn server_answering(response: ResponseTemplate) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(response)
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn tells_why_the_provider_failed() {
        let limited = server_answering(ResponseTemplate::new(429)).await;
        let failing = server_answering(ResponseTemplate::new(503)).await;
        let slow =
            server_answering(ResponseTemplate::new(200).set_delay(Duration::from_secs(2))).await;
        let fast_timeout = |url| RpcClient::with_timeout(url, Duration::from_millis(100));

        let cases = [
            (RpcClient::new(limited.uri()), ProviderFailure::RateLimited),
            (RpcClient::new(failing.uri()), ProviderFailure::Status(503)),
            (fast_timeout(slow.uri()), ProviderFailure::TimedOut),
            (
                RpcClient::new("http://127.0.0.1:9"),
                ProviderFailure::Unreachable,
            ),
        ];
        for (client, expected) in cases {
            let url = client.url().to_owned();
            let error = failing_call(client).await;
            assert_eq!(error.provider_failure(), Some(expected), "{error}");
            let message = error.provider_message(Some("PROVIDER_VARIABLE")).unwrap();
            assert!(
                message.starts_with(&format!("the RPC provider {url} "))
                    && message.ends_with("pass --rpc-url <URL> or set PROVIDER_VARIABLE"),
                "{message}"
            );
        }
    }

    #[tokio::test]
    async fn a_rate_limit_reads_as_one_line_with_the_way_out() {
        let server = server_answering(ResponseTemplate::new(429)).await;
        let error = failing_call(RpcClient::new(server.uri())).await;
        assert_eq!(
            error.provider_message(None).unwrap(),
            format!(
                "the RPC provider {} is limiting requests (HTTP 429). Wait and retry, or use \
                 another provider: pass --rpc-url <URL>",
                server.uri()
            )
        );
    }

    #[tokio::test]
    async fn an_answer_with_a_json_rpc_error_is_not_the_provider_failing() {
        let server = server_returning(json!({
            "jsonrpc": "2.0", "id": 1,
            "error": {"code": -32602, "message": "invalid key"},
        }))
        .await;
        let error = failing_call(RpcClient::new(server.uri())).await;
        assert_eq!(error.provider_failure(), None);
        assert_eq!(error.provider_message(None), None);
    }

    #[tokio::test]
    async fn rejects_a_response_without_result_or_error() {
        let server = server_returning(json!({"jsonrpc": "2.0", "id": 1})).await;

        let error = RpcClient::new(server.uri())
            .call::<_, serde_json::Value>("anyMethod", json!({}))
            .await
            .unwrap_err();

        assert!(matches!(error, Error::InvalidResponse { .. }), "{error}");
    }
}
