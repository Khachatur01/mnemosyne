//! A Telegram bot for Mnemosyne, run as its own process.
//!
//! It is a client of `mnemosyne-server`'s REST API like the CLI and the web
//! UI: each chat is linked to a user by a one-time code and then acts with a
//! token of that user's, so the service makes every access decision. The bot
//! holds the Telegram token; the service sends reminders to it through an
//! ordinary webhook channel.

pub mod api;
pub mod bot;
pub mod push;
pub mod state;

pub use api::{HttpTelegram, TelegramApi, TelegramError};
pub use bot::{Bot, PushError};
pub use push::push_router;
pub use state::{BotState, StateError};
