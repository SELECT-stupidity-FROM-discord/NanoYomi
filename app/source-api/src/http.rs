use crate::{Fetched, SourceError};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Request {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

impl Request {
    #[must_use]
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            method: "GET".to_owned(),
            url: url.into(),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn post(url: impl Into<String>, body: Vec<u8>) -> Self {
        Self {
            method: "POST".to_owned(),
            url: url.into(),
            body: Some(body),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.to_owned(), value.into()));
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub code: u16,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    #[must_use]
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.code)
    }

    pub fn success(self) -> Result<Self, SourceError> {
        if self.is_success() {
            Ok(self)
        } else {
            Err(SourceError::Http { code: self.code })
        }
    }

    #[must_use]
    pub fn into_fetched(self) -> Fetched {
        Fetched {
            content_type: self
                .header("content-type")
                .unwrap_or("application/octet-stream")
                .to_owned(),
            body: self.body,
        }
    }
}

#[async_trait::async_trait]
pub trait Http: Send + Sync {
    async fn send(&self, request: Request) -> Result<Response, SourceError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn into_fetched_keeps_the_body_and_content_type() {
        let response = Response {
            code: 200,
            url: String::new(),
            headers: vec![("Content-Type".to_owned(), "image/png".to_owned())],
            body: vec![1, 2],
        };
        assert_eq!(
            response.clone().into_fetched(),
            Fetched {
                content_type: "image/png".to_owned(),
                body: vec![1, 2]
            }
        );
        let bare = Response {
            headers: Vec::new(),
            ..response
        };
        assert_eq!(bare.into_fetched().content_type, "application/octet-stream");
    }
}
