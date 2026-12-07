use vapor_shared::logging::GlobalComponentLogger;

static LOGGER: GlobalComponentLogger = GlobalComponentLogger::new(
    "providers",
    vapor_shared::constants::runtime::DAEMON_LOG_FILE_NAME,
);

pub fn debug(message: &str, metadata: &[(&str, String)]) {
    LOGGER.debug(message, metadata)
}

pub fn info(message: &str, metadata: &[(&str, String)]) {
    #[cfg(test)]
    seen::note(message, metadata);
    LOGGER.info(message, metadata)
}

pub fn warning(message: &str, metadata: &[(&str, String)]) {
    LOGGER.warning(message, metadata)
}

pub fn error(message: &str, metadata: &[(&str, String)]) {
    LOGGER.error(message, metadata)
}

/// The INFO lines that this thread wrote, for a test that checks what
/// a line holds. Each test runs on a thread of its own.
#[cfg(test)]
pub(crate) mod seen {
    use std::cell::RefCell;

    thread_local! {
        static LINES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn note(message: &str, metadata: &[(&str, String)]) {
        let fields: Vec<String> = metadata
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect();
        LINES.with(|lines| {
            lines
                .borrow_mut()
                .push(format!("{message}. {}", fields.join(" ")))
        });
    }

    /// The lines since the last take.
    pub(crate) fn take() -> Vec<String> {
        LINES.with(|lines| lines.take())
    }
}
