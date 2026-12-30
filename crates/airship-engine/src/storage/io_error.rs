use std::{fmt, io};

pub(super) fn display(error: &io::Error, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    let code = error.get_ref().and_then(|cause| {
        if let Some(cause) = cause.downcast_ref::<airship_protocol::ipc::bulk::Error>() {
            Some(cause.code())
        } else if cause.is::<tokio::time::error::Elapsed>() {
            Some("deadline_exceeded")
        } else {
            None
        }
    });
    match code {
        Some(code) => write!(formatter, "Storage IO failure ({code})"),
        None => write!(formatter, "Storage IO failure ({})", error.kind()),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn io_summaries_name_typed_causes_without_forwarding_free_text() {
        use crate::storage::Error;
        use airship_protocol::ipc::bulk;
        use std::io;

        assert_eq!(
            Error::Io(io::Error::other(bulk::Error::TransferCapacity)).to_string(),
            "Storage IO failure (bulk_transfer_capacity)"
        );
        assert_eq!(
            Error::Io(io::Error::other(bulk::Error::Io(io::Error::other(
                "/private/fixture: sensitive failure"
            ))))
            .to_string(),
            "Storage IO failure (bulk_io)"
        );
        assert_eq!(
            Error::Io(io::Error::other(
                "bulk_transfer_capacity: /private/fixture sensitive failure"
            ))
            .to_string(),
            "Storage IO failure (other error)"
        );
    }
}
