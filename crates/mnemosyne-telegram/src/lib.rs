//! A Telegram bot for Mnemosyne, run as its own process.
//!
//! It is a client of `mnemosyne-server`'s REST API like the CLI and the web
//! UI: a chat is linked by a one-time code, which the service trades for the
//! owner token, and then acts with that token. The bot holds the Telegram
//! token; the service sends reminders to it through an ordinary webhook
//! channel, and the bot passes each one to every linked chat.

pub mod api;
pub mod bot;
pub mod push;
pub mod state;

pub use api::{HttpTelegram, TelegramApi, TelegramError};
pub use bot::{Bot, PushError};
pub use push::push_router;
pub use state::{BotState, StateError};
