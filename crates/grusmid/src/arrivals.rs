use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use tonic::Status;
use tonic::body::Body;
use tonic::codegen::http::{Request, Response};
use tower::Service;

use crate::api::Peer;
use crate::room::{Room, Turns};

#[derive(Clone)]
pub(crate) struct Arrivals<S> {
    pub(crate) inner: S,
    pub(crate) calls: Room,
    pub(crate) turns: Turns,
}

impl<S> Service<Request<Body>> for Arrivals<S>
where
    S: Service<Request<Body>, Response = Response<Body>> + Clone + Send + 'static,
    S::Future: Send,
{
    type Response = Response<Body>;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, context: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(context)
    }

    fn call(&mut self, mut request: Request<Body>) -> Self::Future {
        let waiting = self.inner.clone();
        let mut ready = std::mem::replace(&mut self.inner, waiting);
        let (calls, turns) = (self.calls.clone(), self.turns.clone());
        Box::pin(async move {
            let Some(uid) = request.extensions().get::<Peer>().map(|peer| peer.uid) else {
                return Ok(Status::internal("the connection has no user").into_http());
            };
            let Some(_seat) = calls.take(uid) else {
                let reason = format!("uid {uid} has too many calls in progress");
                return Ok(Status::resource_exhausted(reason).into_http());
            };
            if let Some(turn) = turns.wait(uid).await {
                request.extensions_mut().insert(Arc::new(turn));
            }
            ready.call(request).await
        })
    }
}
