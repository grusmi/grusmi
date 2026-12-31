use std::sync::Arc;
use std::time::Duration;

use grusmi_abi::Confidentiality;
use grusmi_abi::network::Host;
use grusmi_egress::{Egress, EgressError, Refusal, tls_config};
use grusmi_hal::{DeviceCall, DriverError};
use hyper_util::rt::TokioIo;
use lettre::transport::smtp::Error;
use lettre::transport::smtp::authentication::DEFAULT_MECHANISMS;
use lettre::transport::smtp::client::AsyncSmtpConnection;
use lettre::transport::smtp::commands::{Data, Mail, Rcpt};
use lettre::transport::smtp::extension::ClientId;
use lettre::transport::smtp::response::Severity;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::ServerName;
use tower::Service;

use crate::letter::Letter;
use crate::permanent;
use crate::settings::Settings;
use crate::wire::Wire;

const FAREWELL: Duration = Duration::from_secs(1);
const IN_DOUBT: &str = "it may have taken effect";

#[derive(Clone, Copy)]
enum Moment {
    Greeting,
    Login,
    Sender,
    Recipient,
    Message,
}

impl Moment {
    fn label(self) -> &'static str {
        match self {
            Moment::Greeting => "the greeting",
            Moment::Login => "the login",
            Moment::Sender => "the sender",
            Moment::Recipient => "the recipient",
            Moment::Message => "the message",
        }
    }

    fn explain(self, error: &Error) -> String {
        let label = self.label();
        match error.status() {
            Some(code) => format!("the server refused {label} ({code})"),
            None if error.is_client() && matches!(self, Moment::Login) => {
                "the server offers no login this driver knows".to_owned()
            }
            None => format!("the server cut or garbled the conversation at {label}"),
        }
    }
}

pub(crate) struct Session {
    settings: Settings,
    egress: Egress,
    connector: TlsConnector,
    name: ServerName<'static>,
}

fn server_name(host: &Host) -> Result<ServerName<'static>, String> {
    match host {
        Host::Name(name) => ServerName::try_from(name.clone())
            .map_err(|_| "the setting `server` has a name no certificate can have".to_owned()),
        Host::Address(address) => Ok(ServerName::from(*address)),
    }
}

fn unsent(reason: &str) -> DriverError {
    permanent(format!("nothing was sent: {reason}"))
}

impl Session {
    pub(crate) fn new(settings: Settings, egress: Egress) -> Result<Session, String> {
        let config = tls_config(settings.roots.as_deref())?;
        Ok(Session {
            connector: TlsConnector::from(Arc::new(config)),
            name: server_name(&settings.host)?,
            egress,
            settings,
        })
    }

    pub(crate) async fn send(&self, call: &DeviceCall) -> Result<String, DriverError> {
        let Settings {
            from,
            to,
            confidential,
            timeout: patience,
            ..
        } = &self.settings;
        let letter = Letter::read(call, from, to)?;
        if call.confidentiality == Confidentiality::Confidential && !confidential {
            return Err(permanent("this node does not send confidential data"));
        }
        let seconds = patience.as_secs();
        let mut connection = timeout(*patience, self.prepare(&letter))
            .await
            .map_err(|_| {
                permanent(format!(
                    "ETIMEDOUT: nothing was sent: the server did not answer in {seconds} s"
                ))
            })?
            .map_err(|reason| unsent(&reason))?;
        timeout(*patience, deliver(&mut connection, &letter))
            .await
            .map_err(|_| {
                permanent(format!(
                    "ETIMEDOUT: the server did not confirm the message in {seconds} s; {IN_DOUBT}"
                ))
            })??;
        let _ = timeout(FAREWELL, connection.quit()).await;
        Ok(format!("sent {} bytes to {}", letter.size, letter.to))
    }

    async fn connect(&self) -> Result<Wire, String> {
        let Settings { host, port, .. } = &self.settings;
        let destination = format!("{host}:{port}")
            .parse()
            .map_err(|_| "the setting `server` is not a destination".to_owned())?;
        let tunnel = self
            .egress
            .clone()
            .call(destination)
            .await
            .map_err(|error| match error {
                EgressError::Refused(Refusal::NotListed | Refusal::Private) => {
                    format!("the network of this node does not admit {host}:{port}")
                }
                error => error.to_string(),
            })?;
        self.connector
            .connect(self.name.clone(), TokioIo::new(tunnel))
            .await
            .map(Wire::new)
            .map_err(|error| format!("the server has no valid TLS: {error}"))
    }

    async fn prepare(&self, letter: &Letter) -> Result<AsyncSmtpConnection, String> {
        let at = |moment: Moment| move |error: Error| moment.explain(&error);
        let wire = Box::new(self.connect().await?);
        let mut connection =
            AsyncSmtpConnection::connect_with_transport(wire, &ClientId::default())
                .await
                .map_err(at(Moment::Greeting))?;
        if let Some(credentials) = &self.settings.credentials {
            connection
                .auth(DEFAULT_MECHANISMS, credentials)
                .await
                .map_err(at(Moment::Login))?;
        }
        let from = self.settings.from.clone();
        connection
            .command(Mail::new(Some(from), Vec::new()))
            .await
            .map_err(at(Moment::Sender))?;
        connection
            .command(Rcpt::new(letter.to.clone(), Vec::new()))
            .await
            .map_err(at(Moment::Recipient))?;
        let asked = connection
            .command(Data)
            .await
            .map_err(at(Moment::Message))?;
        if asked.code().severity != Severity::PositiveIntermediate {
            return Err("the server did not ask for the message".to_owned());
        }
        Ok(connection)
    }
}

async fn deliver(connection: &mut AsyncSmtpConnection, letter: &Letter) -> Result<(), DriverError> {
    match connection.message(&letter.content).await {
        Ok(answer) if answer.code().severity == Severity::PositiveCompletion => Ok(()),
        Err(error) if error.status().is_some() => Err(unsent(&Moment::Message.explain(&error))),
        _ => Err(permanent(format!(
            "EINTR: the server did not confirm the message; {IN_DOUBT}"
        ))),
    }
}
