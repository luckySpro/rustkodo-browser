use thiserror::Error;

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("网络错误: {0}")]
    Network(String),
    #[error("请求超时")]
    Timeout,
    #[error("HTTP {status}: {message}")]
    Http { status: u16, message: String },
    #[error("凭据无效或无权限: {0}")]
    Auth(String),
    #[error("对象不存在")]
    NotFound,
    #[error("请求过于频繁 (HTTP {0})")]
    Throttled(u16),
    #[error("归档文件需要先解冻")]
    NeedRestore,
    #[error("响应格式错误: {0}")]
    Decode(String),
    #[error("当前模式不支持该操作: {0}")]
    Unsupported(&'static str),
    #[error("{0}")]
    Invalid(String),
}

/// 错误分类码，写入清单库与界面聚合。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    Network,
    Timeout,
    Server,
    Auth,
    NotFound,
    Throttled,
    NeedRestore,
    Decode,
    Unsupported,
    Invalid,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::Network => "network",
            ErrorCode::Timeout => "timeout",
            ErrorCode::Server => "server",
            ErrorCode::Auth => "auth",
            ErrorCode::NotFound => "not_found",
            ErrorCode::Throttled => "throttled",
            ErrorCode::NeedRestore => "need_restore",
            ErrorCode::Decode => "decode",
            ErrorCode::Unsupported => "unsupported",
            ErrorCode::Invalid => "invalid",
        }
    }
}

impl ClientError {
    pub fn code(&self) -> ErrorCode {
        match self {
            ClientError::Network(_) => ErrorCode::Network,
            ClientError::Timeout => ErrorCode::Timeout,
            ClientError::Http { .. } => ErrorCode::Server,
            ClientError::Auth(_) => ErrorCode::Auth,
            ClientError::NotFound => ErrorCode::NotFound,
            ClientError::Throttled(_) => ErrorCode::Throttled,
            ClientError::NeedRestore => ErrorCode::NeedRestore,
            ClientError::Decode(_) => ErrorCode::Decode,
            ClientError::Unsupported(_) => ErrorCode::Unsupported,
            ClientError::Invalid(_) => ErrorCode::Invalid,
        }
    }

    /// 可重试：网络、超时、5xx、限流。
    pub fn is_retryable(&self) -> bool {
        match self {
            ClientError::Network(_) | ClientError::Timeout | ClientError::Throttled(_) => true,
            ClientError::Http { status, .. } => *status >= 500 || *status == 408 || *status == 499,
            ClientError::Decode(_) => true,
            _ => false,
        }
    }

    /// 应当降低并发（AIMD 的乘性减）。
    pub fn is_congestion(&self) -> bool {
        matches!(self, ClientError::Throttled(_) | ClientError::Timeout)
            || matches!(self, ClientError::Http { status, .. } if *status == 503 || *status == 504)
    }

    pub fn from_status(status: u16, body: &str) -> Self {
        let message = extract_error_message(body);
        // 归档对象未解冻时，各家都用 403 InvalidObjectState，不能当成没有权限
        if body.contains("<Code>InvalidObjectState</Code>") {
            return ClientError::NeedRestore;
        }
        match status {
            401 | 403 => ClientError::Auth(message),
            404 | 612 => ClientError::NotFound,
            429 | 573 => ClientError::Throttled(status),
            _ if message.contains("restore") || message.contains("archive") && status == 400 => {
                ClientError::NeedRestore
            }
            _ => ClientError::Http { status, message },
        }
    }
}

fn extract_error_message(body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
        if let Some(e) = v.get("error").and_then(|e| e.as_str()) {
            return e.to_string();
        }
    }
    if let (Some(a), Some(b)) = (body.find("<Message>"), body.find("</Message>")) {
        if a < b {
            let msg = &body[a + 9..b];
            return match error_code(body) {
                Some(code) => format!("{code}: {msg}"),
                None => msg.to_string(),
            };
        }
    }
    body.chars().take(300).collect()
}

/// S3 风格错误响应里的 `<Code>`。
pub(crate) fn error_code(body: &str) -> Option<&str> {
    let a = body.find("<Code>")? + 6;
    let b = body[a..].find("</Code>")? + a;
    Some(&body[a..b])
}

impl From<reqwest::Error> for ClientError {
    fn from(e: reqwest::Error) -> Self {
        if e.is_timeout() {
            ClientError::Timeout
        } else if e.is_decode() {
            ClientError::Decode(e.to_string())
        } else {
            ClientError::Network(e.to_string())
        }
    }
}

pub type Result<T> = std::result::Result<T, ClientError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify() {
        assert!(
            matches!(ClientError::from_status(403, r#"{"error":"bad token"}"#), ClientError::Auth(m) if m == "bad token")
        );
        assert!(matches!(
            ClientError::from_status(612, ""),
            ClientError::NotFound
        ));
        assert!(ClientError::from_status(503, "").is_retryable());
        assert!(ClientError::from_status(503, "").is_congestion());
        assert!(!ClientError::from_status(400, "x").is_retryable());
        assert!(matches!(
            ClientError::from_status(
                400,
                "<Error><Message>archive file is not restored</Message></Error>"
            ),
            ClientError::NeedRestore
        ));
        assert!(matches!(
            ClientError::from_status(
                403,
                "<Error><Code>InvalidObjectState</Code><Message>x</Message></Error>"
            ),
            ClientError::NeedRestore
        ));
        assert!(matches!(
            ClientError::from_status(
                403,
                "<Error><Code>SignatureDoesNotMatch</Code><Message>no</Message></Error>"
            ),
            ClientError::Auth(m) if m == "SignatureDoesNotMatch: no"
        ));
    }
}
