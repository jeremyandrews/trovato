//! File and media management.
//!
//! Provides file upload, storage, and cleanup functionality.

pub mod address;
pub mod limits;
pub mod metadata;
pub mod migrate;
pub mod prefix;
pub mod range;
pub mod service;
pub mod site_static;
pub mod storage;

pub use limits::{
    DEFAULT_UPLOAD_MAX_FILE_SIZE, MAX_UPLOAD_CEILING, TYPE_GROUPS, UPLOAD_CEILING_VARIABLE,
    UPLOAD_LIMITS_KEY, UploadLimitSummary, UploadLimits, body_limit_for, format_size, parse_size,
};
pub use metadata::{MetadataPolicy, has_stripper};
pub use range::{ByteRange, RangeNotSatisfiable, is_range_not_satisfiable, parse_range_header};
pub use service::{
    ALLOWED_MIME_TYPES, BrowseCursor, BrowseSort, BrowsedFile, EXTENSION_MIME_TYPES,
    FILE_STORE_KEY, FileInfo, FileService, FileStatus, KeptPlace, MIME_TYPE_GROUPS, MediaScope,
    MediaViewer, MetadataChoice, StoreFile, UploadRejected, UploadResult, administers_files,
    mime_for_filename, mime_type_group, resolve_mime_type,
};
pub use storage::{
    FileStorage, FileStream, LocalFileStorage, REMOTE_STARTUP_CHECK_LIMIT, S3Config, S3FileStorage,
    StorageConfig, StorageNotFound, StoreUnreachable, build_storage, check_writable, is_not_found,
    is_unreachable, memory_stream, startup_check,
};
