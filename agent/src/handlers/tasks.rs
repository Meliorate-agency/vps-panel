use crate::error::AgentError;
use crate::ipc::tasks::{TaskEvent, TaskState};
use crate::state::AppState;
use axum::{
    extract::{Path, State},
    response::sse::{Event, KeepAlive, Sse},
    Json,
};
use futures::stream::Stream;
use std::convert::Infallible;
use std::time::Duration;
use tokio::sync::broadcast;

pub async fn list(State(state): State<AppState>) -> Json<Vec<TaskState>> {
    Json(state.tasks.list())
}

pub async fn get(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<TaskState>, AgentError> {
    state.tasks.get(&id).map(Json).ok_or(AgentError::NotFound)
}

pub async fn stream(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, AgentError> {
    let (snapshot, rx) = match state.tasks.subscribe(&id) {
        Some((snapshot, rx)) => (snapshot, Some(rx)),
        None => (state.tasks.get(&id).ok_or(AgentError::NotFound)?, None),
    };
    let stream = make_stream(snapshot, rx);
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

fn make_stream(
    snapshot: TaskState,
    rx: Option<broadcast::Receiver<TaskEvent>>,
) -> impl Stream<Item = Result<Event, Infallible>> {
    async_stream::stream! {
        for line in &snapshot.log {
            yield Ok(Event::default().event("line").data(line.clone()));
        }

        let Some(mut rx) = rx else {
            yield Ok(Event::default()
                .event("done")
                .data(serde_json::to_string(&snapshot.status).unwrap_or_default()));
            return;
        };

        yield Ok(Event::default()
            .event("status")
            .data(serde_json::to_string(&snapshot.status).unwrap_or_default()));

        loop {
            match rx.recv().await {
                Ok(TaskEvent::Line { text }) => {
                    yield Ok(Event::default().event("line").data(text));
                }
                Ok(TaskEvent::Status { status }) => {
                    yield Ok(Event::default()
                        .event("status")
                        .data(serde_json::to_string(&status).unwrap_or_default()));
                }
                Ok(TaskEvent::Done { status }) => {
                    yield Ok(Event::default()
                        .event("done")
                        .data(serde_json::to_string(&status).unwrap_or_default()));
                    break;
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    yield Ok(Event::default().event("error").data("lagged"));
                    break;
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    }
}
