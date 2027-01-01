use std::sync::Arc;

use grusmi_egress::Egress;
use serde_json::Value;

use crate::line::Line;
use crate::wire::{Headers, Reply, Trouble, Wire};

pub(crate) enum Source {
    Remote(Arc<Wire>),
    Local(Egress),
}

#[derive(Clone)]
pub(crate) enum Link {
    Remote(Arc<Wire>),
    Local(Arc<Line>),
}

impl Source {
    pub(crate) async fn connect(&self) -> Result<Link, Trouble> {
        match self {
            Source::Remote(wire) => Ok(Link::Remote(Arc::clone(wire))),
            Source::Local(egress) => Line::open(egress).await.map(Arc::new).map(Link::Local),
        }
    }
}

impl Link {
    pub(crate) fn is_local(&self) -> bool {
        matches!(self, Link::Local(_))
    }

    pub(crate) fn is_open(&self) -> bool {
        match self {
            Link::Remote(_) => true,
            Link::Local(line) => line.is_open(),
        }
    }

    pub(crate) async fn ask(
        &self,
        message: &Value,
        headers: Headers,
        limit: usize,
    ) -> Result<Reply, Trouble> {
        match self {
            Link::Remote(wire) => wire.ask(message, headers, limit).await,
            Link::Local(line) => line.ask(message, limit).await,
        }
    }

    pub(crate) async fn notify(&self, message: &Value, headers: Headers) -> Result<(), Trouble> {
        match self {
            Link::Remote(wire) => wire.notify(message, headers).await,
            Link::Local(line) => line.notify(message).await,
        }
    }
}
