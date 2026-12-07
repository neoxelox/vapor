use vapor_shared::logging::GlobalComponentLogger;

static LOGGER: GlobalComponentLogger = GlobalComponentLogger::new(
    "vapord",
    vapor_shared::constants::runtime::DAEMON_LOG_FILE_NAME,
);

pub fn log(level: vapor_shared::logging::LogLevel, message: &str, metadata: &[(&str, String)]) {
    LOGGER.log(level, message, metadata)
}

pub fn debug(message: &str, metadata: &[(&str, String)]) {
    LOGGER.debug(message, metadata)
}

pub fn info(message: &str, metadata: &[(&str, String)]) {
    LOGGER.info(message, metadata)
}

pub fn warning(message: &str, metadata: &[(&str, String)]) {
    LOGGER.warning(message, metadata)
}

pub fn error(message: &str, metadata: &[(&str, String)]) {
    LOGGER.error(message, metadata)
}
