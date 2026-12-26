//! A failure before submitting a message has different recovery semantics from
//! a lost response. Keep the distinction until the task journal handles it.
use crate::common::error::Error;

pub(super) type SendResult<T> = Result<T, SendFailure>;
pub(super) type DeliveryResult<T> = Result<T, DeliveryFailure>;

#[derive(Debug)]
pub(super) struct SendFailure {
    error: Error,
    member: Option<usize>,
    submitted: bool,
}

impl From<Error> for SendFailure {
    fn from(error: Error) -> Self {
        Self {
            error,
            member: None,
            submitted: false,
        }
    }
}

impl SendFailure {
    pub fn preparing(index: usize, error: Error) -> Self {
        Self {
            member: Some(index),
            ..error.into()
        }
    }

    pub fn submitted(error: Error) -> Self {
        Self {
            submitted: true,
            ..error.into()
        }
    }

    pub fn for_sources(self, stage: &'static str, ids: &[i32]) -> DeliveryFailure {
        let source = self
            .member
            .and_then(|index| ids.get(index).copied())
            .or_else(|| {
                ids.first()
                    .copied()
                    .filter(|id| ids.iter().all(|other| other == id))
            });
        DeliveryFailure {
            error: Error::Message(format!("{stage}失败。{}", self.error)),
            source,
            clear_intent: if self.submitted {
                Vec::new()
            } else {
                ids.to_vec()
            },
        }
    }
}

#[derive(Debug)]
pub(super) struct DeliveryFailure {
    pub error: Error,
    // None means a batch-level failure. Never guess which attachment failed.
    pub source: Option<i32>,
    // Only clear intent for a request known not to have been submitted.
    pub clear_intent: Vec<i32>,
}

impl DeliveryFailure {
    pub fn preparing(id: i32, error: Error) -> Self {
        Self {
            error,
            source: Some(id),
            clear_intent: Vec::new(),
        }
    }
}

impl From<Error> for DeliveryFailure {
    fn from(error: Error) -> Self {
        Self {
            error,
            source: None,
            clear_intent: Vec::new(),
        }
    }
}

impl std::fmt::Display for DeliveryFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(f)
    }
}
