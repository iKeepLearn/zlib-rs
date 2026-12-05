//! 错误类型。对应 Go 版本 `internal/ebookmeta/ebookmeta.go` 里声明的错误值。

#[derive(thiserror::Error, Debug)]
pub enum EbookMetaError {
    #[error("unsupported e-book format")]
    UnsupportedFormat,
    #[error("malformed e-book: {0}")]
    Malformed(String),
    #[error("e-book is encrypted: {0}")]
    Encrypted(String),
    #[error("e-book has no cover")]
    NoCover,
    #[error("text has characters this e-book's character set cannot store")]
    Unrepresentable,
    #[error("cover image is larger than {0} MiB")]
    CoverTooLarge(usize),
    #[error("cover must be a JPEG, PNG, GIF or WebP image")]
    InvalidCoverFormat,
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("zip error: {0}")]
    Zip(String),
    #[error("xml error: {0}")]
    Xml(String),
}

impl From<zip::result::ZipError> for EbookMetaError {
    fn from(e: zip::result::ZipError) -> Self {
        EbookMetaError::Zip(e.to_string())
    }
}

impl From<quick_xml::Error> for EbookMetaError {
    fn from(e: quick_xml::Error) -> Self {
        EbookMetaError::Xml(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, EbookMetaError>;
