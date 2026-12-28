//! A Telegram bot for Mnemosyne, run as its own service.
//!
//! It is a client of `mnemosyne-server`'s REST API like the CLI and the web
//! UI, acting with the owner token it is given when the owner signs in on
//! its page. It has its own API and page (see [`manage`]) for its Telegram
//! token, pairing chats with one-time codes, and conversation settings; the
//! service knows nothing about chats. The service sends attention events to it
//! through an ordinary webhook channel, and the bot passes each one to every
//! paired chat.

pub mod api;
pub mod bot;
pub mod manage;
pub mod model;
pub mod push;
pub mod secrets;
pub mod state;

pub use api::{HttpTelegram, TelegramApi, TelegramConnector, TelegramError};
pub use bot::{Bot, PushError, SetTokenError};
pub use manage::manage_router;
pub use push::push_router;
pub use state::{BotState, ChatSettings, StateError};
