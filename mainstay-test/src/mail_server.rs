//! A stand-in for a mail server, on 127.0.0.1 only. It keeps what it is given and sends
//! nothing on.

use std::{
    io,
    sync::{Arc, Mutex},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        ServerConfig,
        crypto::ring,
        pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    },
};

/// The only ones it lets in, if someone signs in at all.
pub const USER: &str = "stand-in-user";
pub const PASSWORD: &str = "stand-in-password";

/// How it treats whoever connects. A refusal is the whole answer, such as
/// `550 5.1.1 no such user`; put `\r\n` between its lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum How {
    Works,
    /// It thinks before each answer.
    Slow(Duration),
    /// It takes the connection and never says a word.
    Silent,
    /// It offers no way to sign in.
    NoSignIn,
    RefusesSignIn(&'static str),
    /// It refuses the receiver, and never answers to the goodbye.
    RefusesAndFallsSilent(&'static str),
    RefusesReceiver(&'static str),
    RefusesContent(&'static str),
    /// It never answers to the content of an email, though it may have taken it.
    SilentAfterContent,
    /// It begins to answer to the content of an email and stops halfway.
    HalfAnswer,
    /// It goes away after the content, without a word.
    ClosesAfterContent,
    /// It takes the email, and never answers to the goodbye.
    SilentAtTheEnd,
    /// It thinks before it takes the email, and never answers to the goodbye.
    TakesLate(Duration),
    /// Encrypted, from the first byte or after `STARTTLS`, with a certificate that it made
    /// itself.
    SelfSigned {
        starttls: bool,
    },
}

#[derive(Default)]
struct Seen {
    connections: usize,
    sign_ins: usize,
    begun: usize,
    emails: Vec<Received>,
}

/// An email that it has taken.
#[derive(Debug, Clone)]
pub struct Received {
    pub from: String,
    pub to: String,
    /// All of it as it came, with `\n` for each end of a line.
    pub raw: String,
}

pub struct MailServer {
    pub port: u16,
    how: Arc<Mutex<How>>,
    seen: Arc<Mutex<Seen>>,
}

impl MailServer {
    pub async fn start(how: How) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let how = Arc::new(Mutex::new(how));
        let seen = Arc::<Mutex<Seen>>::default();
        let server = Self {
            port,
            how: how.clone(),
            seen: seen.clone(),
        };
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                seen.lock().unwrap().connections += 1;
                let how = *how.lock().unwrap();
                let seen = seen.clone();
                tokio::spawn(async move {
                    if let How::SelfSigned { starttls } = how {
                        if let Ok(stream) = encrypted(stream, starttls).await {
                            Talk::new(stream, how, seen).run(starttls).await;
                        }
                    } else {
                        Talk::new(stream, how, seen).run(false).await;
                    }
                });
            }
        });
        server
    }

    /// From the next connection on.
    pub fn is_now(&self, how: How) {
        *self.how.lock().unwrap() = how;
    }

    pub fn connections(&self) -> usize {
        self.seen.lock().unwrap().connections
    }

    pub fn sign_ins(&self) -> usize {
        self.seen.lock().unwrap().sign_ins
    }

    /// How often someone began an email, whether or not it was taken.
    pub fn begun(&self) -> usize {
        self.seen.lock().unwrap().begun
    }

    /// Those that it took.
    pub fn emails(&self) -> Vec<Received> {
        self.seen.lock().unwrap().emails.clone()
    }
}

/// The connection once it is encrypted; an error if the other side refuses the certificate.
async fn encrypted(
    mut stream: TcpStream,
    starttls: bool,
) -> io::Result<impl AsyncRead + AsyncWrite + Send> {
    let certificate = include_bytes!("../data/stand_in.cert.pem");
    let key = include_bytes!("../data/stand_in.key.pem");
    // Deprecated for want of post-quantum algorithms, which no test needs.
    #[allow(deprecated)]
    let config = ServerConfig::builder_with_provider(Arc::new(ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from_pem_slice(certificate).unwrap()],
            PrivateKeyDer::from_pem_slice(key).unwrap(),
        )
        .unwrap();
    if starttls {
        let mut lines = BufReader::new(&mut stream);
        lines.get_mut().write_all(b"220 stand-in\r\n").await?;
        for answer in ["250-stand-in\r\n250 STARTTLS\r\n", "220 go on\r\n"] {
            lines.read_line(&mut String::new()).await?;
            lines.get_mut().write_all(answer.as_bytes()).await?;
        }
    }
    TlsAcceptor::from(Arc::new(config)).accept(stream).await
}

struct Talk {
    lines: BufReader<Box<dyn AsyncRead + Send + Unpin>>,
    out: Box<dyn AsyncWrite + Send + Unpin>,
    how: How,
    seen: Arc<Mutex<Seen>>,
}

impl Talk {
    fn new<S>(stream: S, how: How, seen: Arc<Mutex<Seen>>) -> Self
    where
        S: AsyncRead + AsyncWrite + Send + 'static,
    {
        let (read, out) = tokio::io::split(stream);
        Self {
            lines: BufReader::new(Box::new(read)),
            out: Box::new(out),
            how,
            seen,
        }
    }

    async fn say(&mut self, text: &str) {
        if let How::Slow(pause) = self.how {
            tokio::time::sleep(pause).await;
        }
        self.write(&format!("{text}\r\n")).await;
    }

    async fn write(&mut self, text: &str) {
        // Whoever has gone hears nothing.
        let _ = self.out.write_all(text.as_bytes()).await;
        let _ = self.out.flush().await;
    }

    /// Until the other side goes.
    async fn say_nothing(&mut self) {
        while self.line().await.is_some() {}
    }

    async fn line(&mut self) -> Option<String> {
        let mut line = String::new();
        match self.lines.read_line(&mut line).await {
            Ok(1..) => Some(line.trim_end_matches(['\r', '\n']).into()),
            _ => None,
        }
    }

    /// The content of an email up to its lone dot; `None` if the other side went.
    async fn content(&mut self) -> Option<String> {
        let mut raw = String::new();
        loop {
            match self.line().await?.as_str() {
                "." => return Some(raw),
                // A dot at the start of a line was doubled for the way.
                line => raw += &format!("{}\n", line.strip_prefix('.').unwrap_or(line)),
            }
        }
    }

    async fn run(mut self, was_greeted: bool) {
        if self.how == How::Silent {
            return self.say_nothing().await;
        }
        if !was_greeted {
            self.say("220 stand-in").await;
        }
        let (mut from, mut to) = (String::new(), String::new());
        while let Some(line) = self.line().await {
            let (command, rest) = line.split_once(' ').unwrap_or((&line, ""));
            match (command, self.how) {
                ("EHLO", How::NoSignIn) => self.say("250 stand-in").await,
                ("EHLO", _) => self.say("250-stand-in\r\n250 AUTH PLAIN LOGIN").await,
                ("AUTH", How::RefusesSignIn(answer)) => self.say(answer).await,
                ("AUTH", _) => {
                    let right = STANDARD.encode(format!("\0{USER}\0{PASSWORD}"));
                    if rest == format!("PLAIN {right}") {
                        self.seen.lock().unwrap().sign_ins += 1;
                        self.say("235 2.7.0 welcome").await;
                    } else {
                        self.say("535 5.7.8 not you").await;
                    }
                }
                ("MAIL", _) => {
                    self.seen.lock().unwrap().begun += 1;
                    from = address(rest);
                    self.say("250 2.1.0 ok").await;
                }
                ("RCPT", How::RefusesReceiver(answer) | How::RefusesAndFallsSilent(answer)) => {
                    self.say(answer).await;
                }
                ("RCPT", _) => {
                    to = address(rest);
                    self.say("250 2.1.5 ok").await;
                }
                ("DATA", _) => {
                    self.say("354 go on").await;
                    let Some(raw) = self.content().await else {
                        return;
                    };
                    match self.how {
                        How::SilentAfterContent => return self.say_nothing().await,
                        How::HalfAnswer => {
                            self.write("250 2.0").await;
                            return self.say_nothing().await;
                        }
                        How::ClosesAfterContent => return,
                        How::TakesLate(pause) => tokio::time::sleep(pause).await,
                        _ => {}
                    }
                    match self.how {
                        How::RefusesContent(answer) => self.say(answer).await,
                        _ => {
                            let (from, to) = (from.clone(), to.clone());
                            let email = Received { from, to, raw };
                            self.seen.lock().unwrap().emails.push(email);
                            self.say("250 2.0.0 taken").await;
                        }
                    }
                }
                ("NOOP", _) => self.say("250 2.0.0 ok").await,
                (
                    "QUIT",
                    How::SilentAtTheEnd | How::TakesLate(_) | How::RefusesAndFallsSilent(_),
                ) => {
                    return self.say_nothing().await;
                }
                ("QUIT", _) => return self.say("221 2.0.0 bye").await,
                _ => self.say("502 5.5.1 what?").await,
            }
        }
    }
}

/// Of `FROM:<me@example.com> …`.
fn address(text: &str) -> String {
    let found = text
        .split_once('<')
        .and_then(|(_, rest)| rest.split_once('>'));
    found.map(|(address, _)| address).unwrap_or_default().into()
}

#[cfg(test)]
mod tests {
    use lettre::{
        AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor,
        transport::smtp::authentication::Credentials,
    };

    use super::*;

    fn message(body: &str) -> Message {
        Message::builder()
            .from("App <app@example.com>".parse().unwrap())
            .to("me@example.com".parse().unwrap())
            .subject("Hello")
            .body(body.to_string())
            .unwrap()
    }

    fn client(server: &MailServer, password: &str) -> AsyncSmtpTransport<Tokio1Executor> {
        AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous("127.0.0.1")
            .port(server.port)
            .credentials(Credentials::new(USER.into(), password.into()))
            .build()
    }

    #[tokio::test]
    async fn it_keeps_what_a_real_client_sends() {
        let server = MailServer::start(How::Works).await;
        client(&server, PASSWORD)
            .send(message("one\r\n.two"))
            .await
            .unwrap();
        let [email] = &server.emails()[..] else {
            panic!("one email")
        };
        assert_eq!(
            (email.from.as_str(), email.to.as_str()),
            ("app@example.com", "me@example.com")
        );
        assert!(email.raw.contains("Subject: Hello\n"), "{}", email.raw);
        assert!(email.raw.contains("\n\none\n.two\n"), "{}", email.raw);
        assert_eq!(
            (server.connections(), server.sign_ins(), server.begun()),
            (1, 1, 1)
        );
    }

    #[tokio::test]
    async fn it_refuses_as_it_is_told() {
        let server = MailServer::start(How::Works).await;
        let refused = client(&server, "other").send(message("x")).await;
        assert_eq!(refused.unwrap_err().status().unwrap().to_string(), "535");
        for how in [
            How::RefusesSignIn("554 no"),
            How::RefusesReceiver("554 no"),
            How::RefusesContent("554 no"),
        ] {
            server.is_now(how);
            let refused = client(&server, PASSWORD).send(message("x")).await;
            let status = refused.unwrap_err().status().unwrap().to_string();
            assert_eq!(status, "554", "{how:?}");
        }
        assert!(server.emails().is_empty());
    }
}
