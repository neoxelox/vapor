use vapor_shared::logging::GlobalComponentLogger;

static LOGGER: GlobalComponentLogger = GlobalComponentLogger::new(
    "vapord",
    vapor_shared::constants::runtime::DAEMON_LOG_FILE_NAME,
);

pub fn log(level: vapor_shared::logging::LogLevel, message: &str, metadata: &[(&str, String)]) {
    #[cfg(test)]
    kept::note(message, metadata);
    LOGGER.log(level, message, metadata)
}

pub fn debug(message: &str, metadata: &[(&str, String)]) {
    #[cfg(test)]
    kept::note(message, metadata);
    LOGGER.debug(message, metadata)
}

pub fn info(message: &str, metadata: &[(&str, String)]) {
    #[cfg(test)]
    kept::note(message, metadata);
    LOGGER.info(message, metadata)
}

pub fn warning(message: &str, metadata: &[(&str, String)]) {
    #[cfg(test)]
    kept::note(message, metadata);
    LOGGER.warning(message, metadata)
}

pub fn error(message: &str, metadata: &[(&str, String)]) {
    #[cfg(test)]
    kept::note(message, metadata);
    LOGGER.error(message, metadata)
}

/// The lines of this thread, for a test that keeps them.
#[cfg(test)]
pub(crate) mod kept {
    use std::cell::RefCell;

    thread_local! {
        static LINES: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
    }

    pub fn begin() {
        LINES.set(Some(Vec::new()));
    }

    pub fn take() -> Vec<String> {
        LINES.with_borrow_mut(|lines| lines.as_mut().map(std::mem::take).unwrap_or_default())
    }

    pub(super) fn note(message: &str, metadata: &[(&str, String)]) {
        LINES.with_borrow_mut(|lines| {
            if let Some(lines) = lines {
                lines.push(format!("{message} {metadata:?}"));
            }
        });
    }
}
