//! Database access: [`Connector`] opens connections (libpq environment, AWS
//! RDS IAM tokens, backoff), and [`Db`] is the supervised connection that
//! polls run on.

mod connection;
mod connector;

pub use connection::{BoxFuture, Db, DbError, HealthCheck};
pub use connector::Connector;
