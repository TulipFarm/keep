use chrono::{DateTime, Utc};
use rusqlite::types::{Assign, FromSql, FromSqlError, FromSqlResult, ToSql, ValueRef};
use serde::Serialize;
use serde::de::DeserializeOwned;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Micros(pub DateTime<Utc>);

impl ToSql for Micros {
    fn to_sql(&self, to: Assign<'_>) -> rusqlite::Result<()> {
        self.0.timestamp_micros().to_sql(to)
    }
}

impl FromSql for Micros {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let micros = value.as_i64()?;
        DateTime::from_timestamp_micros(micros)
            .map(Self)
            .ok_or(FromSqlError::OutOfRange(micros))
    }
}

#[derive(Clone, Debug)]
pub struct Json<T>(pub T);

impl<T: Serialize> ToSql for Json<T> {
    fn to_sql(&self, to: Assign<'_>) -> rusqlite::Result<()> {
        serde_json::to_string(&self.0)
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(e.into()))?
            .to_sql(to)
    }
}

impl<T: DeserializeOwned> FromSql for Json<T> {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        serde_json::from_str(value.as_str()?)
            .map(Self)
            .map_err(|e| FromSqlError::Other(e.into()))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Floats(pub Vec<f32>);

impl ToSql for Floats {
    fn to_sql(&self, to: Assign<'_>) -> rusqlite::Result<()> {
        to_bytes(&self.0).to_sql(to)
    }
}

impl FromSql for Floats {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let (floats, _) = value.as_blob()?.as_chunks::<4>();
        Ok(Self(
            floats.iter().map(|b| f32::from_le_bytes(*b)).collect(),
        ))
    }
}

pub(crate) fn to_bytes(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

pub fn list<S: AsRef<str>>(items: impl IntoIterator<Item = S>) -> String {
    let mut out = String::from("[");
    for item in items {
        if out.len() > 1 {
            out.push(',');
        }
        out.push_str(&serde_json::Value::from(item.as_ref()).to_string());
    }
    out.push(']');
    out
}
