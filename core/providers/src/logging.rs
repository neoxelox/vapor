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
    seen::info(message, metadata);
    LOGGER.info(message, metadata)
}

pub fn warning(message: &str, metadata: &[(&str, String)]) {
    #[cfg(test)]
    seen::warning(message, metadata);
    LOGGER.warning(message, metadata)
}

pub fn error(message: &str, metadata: &[(&str, String)]) {
    LOGGER.error(message, metadata)
}

/// The INFO and WARNING lines that this thread wrote, for a test that
/// checks what a line holds. Each test runs on a thread of its own.
#[cfg(test)]
pub(crate) mod seen {
    use std::cell::RefCell;
    use std::thread::LocalKey;

    type Lines = RefCell<Vec<String>>;

    thread_local! {
        static INFO: Lines = const { RefCell::new(Vec::new()) };
        static WARNING: Lines = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn info(message: &str, metadata: &[(&str, String)]) {
        note(&INFO, message, metadata);
    }

    pub(super) fn warning(message: &str, metadata: &[(&str, String)]) {
        note(&WARNING, message, metadata);
    }

    fn note(lines: &'static LocalKey<Lines>, message: &str, metadata: &[(&str, String)]) {
        let fields: Vec<String> = metadata
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect();
        lines.with(|lines| {
            lines
                .borrow_mut()
                .push(format!("{message}. {}", fields.join(" ")))
        });
    }

    /// The INFO lines since the last take of them.
    pub(crate) fn take() -> Vec<String> {
        INFO.with(|lines| lines.take())
    }

    /// The WARNING lines since the last take of them.
    pub(crate) fn take_warnings() -> Vec<String> {
        WARNING.with(|lines| lines.take())
    }
}
