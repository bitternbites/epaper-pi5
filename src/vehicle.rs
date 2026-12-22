//! Fixed-length alphanumeric vehicle identifier types (`SerialNumber` and `Vincode`).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{Error, Result};

pub const SN_LEN: usize = 25;
pub const VIN_LEN: usize = 17;

pub type SerialNumber = Fixed<SN_LEN>;
pub type Vincode = Fixed<VIN_LEN>;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Fixed<const N: usize>([u8; N]);

impl<const N: usize> Fixed<N> {
    pub fn parse(s: &str) -> Result<Self> {
        let bytes = s.as_bytes();
        if bytes.len() != N || !bytes.iter().all(u8::is_ascii_alphanumeric) {
            return Err(if N == SN_LEN {
                Error::InvalidSn(s.to_owned())
            } else {
                Error::InvalidVin(s.to_owned())
            });
        }
        let mut buf = [0u8; N];
        buf.copy_from_slice(bytes);
        Ok(Self(buf))
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).expect("identifier bytes must be valid ASCII")
    }
}

impl<const N: usize> From<&[u8; N]> for Fixed<N> {
    fn from(bytes: &[u8; N]) -> Self {
        assert!(
            bytes.iter().all(u8::is_ascii_alphanumeric),
            "Fixed<N> bytes must be ASCII alphanumeric"
        );
        Self(*bytes)
    }
}

impl<const N: usize> FromStr for Fixed<N> {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s)
    }
}

impl<const N: usize> fmt::Display for Fixed<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl<const N: usize> fmt::Debug for Fixed<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl<const N: usize> Serialize for Fixed<N> {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de, const N: usize> Deserialize<'de> for Fixed<N> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct IdVisitor<const N: usize>;
        impl<const N: usize> serde::de::Visitor<'_> for IdVisitor<N> {
            type Value = Fixed<N>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "a {N}-byte ASCII alphanumeric identifier")
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> std::result::Result<Fixed<N>, E> {
                Fixed::<N>::parse(v).map_err(E::custom)
            }
        }
        d.deserialize_str(IdVisitor::<N>)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serial_number_and_vincode_enforce_exact_length_and_charset() {
        assert!(SerialNumber::parse("FTF62A178821B26AR00018A22").is_ok());
        assert!(SerialNumber::parse("ftf62a178821b26ar00018a22").is_ok());
        assert!(SerialNumber::parse("ET0001").is_err());
        assert!(SerialNumber::parse("FTF62A178821B26AR00018-22").is_err());
        assert!(Vincode::parse("RJ021ME35VS001301").is_ok());
        assert!(Vincode::parse("RJ021ME35VS0013-1").is_err());
        assert!(Vincode::parse("SHORTVIN").is_err());
    }
}
