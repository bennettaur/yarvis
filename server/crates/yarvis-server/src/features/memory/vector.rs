//! pgvector's `vector` type as a sqlx bind parameter, in the binary format.
//!
//! The `pgvector` crate supports sqlx 0.8 only, and the server is on 0.9, so
//! this is the encode half of its impl. Nothing here decodes a vector: no
//! query selects the embedding column, and distances come back as `float8`.

use sqlx::encode::IsNull;
use sqlx::error::BoxDynError;
use sqlx::postgres::{PgArgumentBuffer, PgHasArrayType, PgTypeInfo};
use sqlx::{Encode, Postgres, Type};

/// A borrowed vector, so a bind doesn't copy the embedding.
#[derive(Debug, Clone, Copy)]
pub struct VectorRef<'a>(pub &'a [f32]);

impl Type<Postgres> for VectorRef<'_> {
    fn type_info() -> PgTypeInfo {
        // An extension type, so its OID is looked up by name on first use.
        PgTypeInfo::with_name("vector")
    }
}

impl PgHasArrayType for VectorRef<'_> {
    fn array_type_info() -> PgTypeInfo {
        PgTypeInfo::with_name("_vector")
    }
}

impl Encode<'_, Postgres> for VectorRef<'_> {
    /// `vector_send`'s layout: the dimension and an unused field as int16,
    /// then each element as a big-endian float4.
    fn encode_by_ref(&self, buf: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        let dim = u16::try_from(self.0.len())
            .map_err(|_| format!("a vector of {} dimensions is too long", self.0.len()))?;
        buf.reserve(4 + 4 * self.0.len());
        buf.extend_from_slice(&dim.to_be_bytes());
        buf.extend_from_slice(&0u16.to_be_bytes());
        for value in self.0 {
            buf.extend_from_slice(&value.to_be_bytes());
        }
        Ok(IsNull::No)
    }

    fn size_hint(&self) -> usize {
        4 + 4 * self.0.len()
    }
}
