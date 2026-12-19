use std::sync::Arc;

use futures::AsyncReadExt as _;
use futures::future::BoxFuture;
use gpui_kit::http_client::{AsyncBody, HttpClient, Request, Response, Url, http::HeaderValue};

pub struct UreqClient {
    agent: ureq::Agent,
    user_agent: HeaderValue,
}

impl UreqClient {
    pub fn new() -> Arc<Self> {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .user_agent("ogre")
            .build();
        Arc::new(Self {
            agent: config.into(),
            user_agent: HeaderValue::from_static("ogre"),
        })
    }
}

impl HttpClient for UreqClient {
    fn user_agent(&self) -> Option<&HeaderValue> {
        Some(&self.user_agent)
    }

    fn proxy(&self) -> Option<&Url> {
        None
    }

    fn send(
        &self,
        request: Request<AsyncBody>,
    ) -> BoxFuture<'static, anyhow::Result<Response<AsyncBody>>> {
        let agent = self.agent.clone();
        Box::pin(async move {
            let (parts, mut body) = request.into_parts();
            let mut bytes = Vec::new();
            body.read_to_end(&mut bytes).await?;
            smol::unblock(move || {
                let uri = parts.uri.to_string();
                let mut builder = ureq::http::Request::builder()
                    .method(parts.method.as_str())
                    .uri(&uri);
                for (name, value) in parts.headers.iter() {
                    builder = builder.header(name.as_str(), value.as_bytes());
                }
                let response = agent.run(builder.body(bytes)?)?;
                let (head, mut body) = response.into_parts();
                let bytes = body.with_config().limit(64 * 1024 * 1024).read_to_vec()?;
                let mut out = Response::builder().status(head.status.as_u16());
                for (name, value) in head.headers.iter() {
                    out = out.header(name.as_str(), value.as_bytes());
                }
                Ok(out.body(AsyncBody::from(bytes))?)
            })
            .await
        })
    }
}
