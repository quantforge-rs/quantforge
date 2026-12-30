//! QuantForge instances talking to each other as clients. [`client`] speaks
//! a server's routes, in the wire format of [`protocol`](crate::protocol):
//! like the server's own routes it is held to the protocol, and it uses
//! nothing else of the crate, so what it sends and reads is exactly what
//! the protocol specifies. [`source`] is a server's bars behind the port
//! the engines read market data through: it asks through the client, and
//! turns what the protocol carries into the model's candles.

pub mod client;
pub mod source;
