use laravel::db::{self, AnyConnection, Builder, Value};
use serde::Serialize;

pub(crate) const CACHE_KEY_NAMESPACE: &str = "lrcq";

pub(crate) fn for_query<M, T>(
    query: &Builder<M>,
    connection: &AnyConnection,
    operation: &str,
    extra: impl Serialize,
) -> Option<String> {
    // Compilation can fail for the base SELECT even when the model read compiles. In that
    // case let Laravel execute and report the native result or error.
    let sql = query.to_sql().ok()?;

    let bindings = sql
        .bindings()
        .iter()
        .map(Binding::from_value)
        .collect::<Option<Vec<_>>>()?;

    serde_json::to_string(&(
        connection.name(),
        connection.driver_name(),
        std::any::type_name::<M>(),
        std::any::type_name::<T>(),
        operation,
        extra,
        sql.text(),
        bindings,
    ))
    .ok()
}

#[derive(Serialize)]
enum Binding<'a> {
    Boolean(Option<bool>),
    SmallInteger(Option<i16>),
    Integer(Option<i32>),
    BigInteger(Option<i64>),
    UnsignedInteger(Option<u64>),
    Real(Option<u32>),
    Double(Option<u64>),
    Text(Option<&'a str>),
    Binary(Option<&'a [u8]>),
    Date(Option<String>),
    Time(Option<String>),
    DateTime(Option<String>),
    Timestamp(Option<String>),
    Decimal(Option<String>),
    Uuid(Option<String>),
    Ulid(Option<String>),
    Vector(Option<Vec<u32>>),
    Json(Option<&'a db::EncodedJson>),
}

impl<'a> Binding<'a> {
    fn from_value(value: &'a Value<'_>) -> Option<Self> {
        Some(match value {
            Value::Boolean(value) => Self::Boolean(*value),
            Value::SmallInteger(value) => Self::SmallInteger(*value),
            Value::Integer(value) => Self::Integer(*value),
            Value::BigInteger(value) => Self::BigInteger(*value),
            Value::UnsignedInteger(value) => Self::UnsignedInteger(*value),
            Value::Real(value) => Self::Real(value.map(f32::to_bits)),
            Value::Double(value) => Self::Double(value.map(f64::to_bits)),
            Value::Text(value) => Self::Text(value.as_deref()),
            Value::Binary(value) => Self::Binary(value.as_deref()),
            Value::Date(value) => Self::Date(value.map(|value| value.to_string())),
            Value::Time(value) => Self::Time(value.map(|value| value.to_string())),
            Value::DateTime(value) => Self::DateTime(value.map(|value| value.to_string())),
            Value::Timestamp(value) => Self::Timestamp(value.map(|value| value.to_string())),
            Value::Decimal(value) => Self::Decimal(value.as_ref().map(ToString::to_string)),
            Value::Uuid(value) => Self::Uuid(value.map(|value| value.to_string())),
            Value::Ulid(value) => Self::Ulid(value.map(|value| value.to_string())),
            Value::Vector(value) => Self::Vector(
                value
                    .as_ref()
                    .map(|values| values.iter().map(|value| value.to_bits()).collect()),
            ),
            Value::Json(value) => Self::Json(value.as_ref()),
            _ => return None,
        })
    }
}
