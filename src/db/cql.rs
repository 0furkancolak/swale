//! The part of the CQL native protocol, version 4, that Swale needs. The usual driver crate adds more than 4 MB
//! to the app.
//!
//! shortcut: talks to the one node in the URL, upgrade when a cluster should stay readable while that node is down.

use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU16, Ordering},
    },
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail};
use tokio::{
    io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, WriteHalf},
    net::TcpStream,
    sync::{mpsc, oneshot},
    time::timeout,
};

use super::http_json::{AnswerTooLarge, MAX_ANSWER_BYTES};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);

const REQUEST_VERSION: u8 = 0x04;
const HEADER_BYTES: usize = 9;
const HAS_WARNINGS: u8 = 0x08;

/// How many copies of a row in the nearest data centre have to answer.
#[derive(Clone, Copy)]
pub enum Consistency {
    /// Enough for looking around.
    OneReplica = 0x000A,
    /// A change that only one copy knows could be lost with it.
    MostReplicas = 0x0006,
}

mod opcode {
    pub const ERROR: u8 = 0x00;
    pub const STARTUP: u8 = 0x01;
    pub const READY: u8 = 0x02;
    pub const AUTHENTICATE: u8 = 0x03;
    pub const QUERY: u8 = 0x07;
    pub const RESULT: u8 = 0x08;
    pub const AUTH_RESPONSE: u8 = 0x0F;
    pub const AUTH_SUCCESS: u8 = 0x10;
}

pub struct Address<'a> {
    pub host: &'a str,
    pub port: u16,
    pub uses_tls: bool,
}

pub struct Connection {
    requests: mpsc::UnboundedSender<Vec<u8>>,
    shared: Arc<Shared>,
    last_stream: AtomicU16,
}

/// What the reading task and the waiting callers both see.
#[derive(Default)]
struct Shared {
    waiting: Mutex<HashMap<u16, oneshot::Sender<Result<Answer>>>>,
    is_closed: AtomicBool,
}

struct Answer {
    opcode: u8,
    body: Vec<u8>,
}

/// One page of an answer. Every row has one value per column.
#[derive(Debug, Default)]
pub struct Rows {
    pub columns: Vec<ColumnType>,
    pub rows: Vec<Vec<Option<String>>>,
    /// Asks for the page after this one. None on the last page.
    pub paging_state: Option<Vec<u8>>,
}

#[derive(Debug)]
pub struct ColumnType {
    pub name: String,
    kind: Kind,
}

impl ColumnType {
    pub fn is_numeric(&self) -> bool {
        use Kind::*;
        matches!(self.kind, BigInt | Counter | Decimal | Double | Float | Int | VarInt | SmallInt | TinyInt)
    }
}

impl Connection {
    pub async fn open(address: Address<'_>, login: Option<(String, String)>) -> Result<Self> {
        timeout(CONNECT_TIMEOUT, async {
            let stream = TcpStream::connect((address.host, address.port)).await?;
            let connection = if address.uses_tls {
                let tls = tokio_native_tls::TlsConnector::from(native_tls::TlsConnector::new()?);
                Self::start(tls.connect(address.host, stream).await?)
            } else {
                Self::start(stream)
            };
            connection.log_in(login).await?;
            Ok(connection)
        })
        .await
        .context(said!("The server did not answer in time"))?
    }

    /// The tasks end when the connection is dropped or breaks. They outlive a caller who stopped waiting, so half a
    /// message is never left on the wire.
    fn start(stream: impl AsyncRead + AsyncWrite + Send + 'static) -> Self {
        let (reading, writing) = tokio::io::split(stream);
        let (requests, queue) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared::default());
        tokio::spawn(write_requests(writing, queue));
        let answers = shared.clone();
        tokio::spawn(async move {
            // The error reaches the waiting callers as a closed connection.
            let _ = read_answers(Box::pin(reading), &answers).await;
            answers.is_closed.store(true, Ordering::Release);
            answers.waiting().clear();
        });
        Self { requests, shared, last_stream: AtomicU16::new(0) }
    }

    pub fn is_closed(&self) -> bool {
        self.shared.is_closed.load(Ordering::Acquire)
    }

    pub async fn query(
        &self,
        statement: &str,
        page_rows: usize,
        paging_state: Option<&[u8]>,
    ) -> Result<Rows> {
        self.query_with(Consistency::OneReplica, statement, page_rows, paging_state).await
    }

    pub async fn query_with(
        &self,
        consistency: Consistency,
        statement: &str,
        page_rows: usize,
        paging_state: Option<&[u8]>,
    ) -> Result<Rows> {
        const HAS_PAGE_SIZE: u8 = 0x04;
        const HAS_PAGING_STATE: u8 = 0x08;
        let mut body = Vec::new();
        put_bytes(&mut body, statement.as_bytes())?;
        body.extend((consistency as u16).to_be_bytes());
        body.push(if paging_state.is_some() { HAS_PAGE_SIZE | HAS_PAGING_STATE } else { HAS_PAGE_SIZE });
        body.extend(i32::try_from(page_rows)?.to_be_bytes());
        if let Some(state) = paging_state {
            put_bytes(&mut body, state)?;
        }
        let answer = timeout(ANSWER_TIMEOUT, self.ask(opcode::QUERY, body));
        let answer = answer.await.context(said!("The server did not answer in time"))??;
        match answer.opcode {
            opcode::RESULT => read_result(&answer.body),
            other => bail!(said!("The server sent the unexpected message %{other}", other)),
        }
    }

    async fn log_in(&self, login: Option<(String, String)>) -> Result<()> {
        let mut options = Vec::new();
        options.extend(1_u16.to_be_bytes());
        put_string(&mut options, "CQL_VERSION")?;
        put_string(&mut options, "3.0.0")?;
        let answer = self.ask(opcode::STARTUP, options).await?;
        match answer.opcode {
            opcode::READY => return Ok(()),
            opcode::AUTHENTICATE => {}
            other => bail!(said!("The server sent the unexpected message %{other}", other)),
        }
        let (user, password) = login.context(said!("The server asks for a user name and a password"))?;
        let mut body = Vec::new();
        put_bytes(&mut body, format!("\0{user}\0{password}").as_bytes())?;
        match self.ask(opcode::AUTH_RESPONSE, body).await?.opcode {
            opcode::AUTH_SUCCESS => Ok(()),
            _ => bail!(said!("The server asks for a kind of login that Swale does not know")),
        }
    }

    async fn ask(&self, opcode: u8, body: Vec<u8>) -> Result<Answer> {
        // Negative streams belong to the server.
        let stream = self.last_stream.fetch_add(1, Ordering::Relaxed) % 0x8000;
        let (sender, answer) = oneshot::channel();
        self.shared.waiting().insert(stream, sender);

        let mut message = Vec::with_capacity(HEADER_BYTES + body.len());
        let flags = 0;
        message.extend([REQUEST_VERSION, flags]);
        message.extend(stream.to_be_bytes());
        message.push(opcode);
        put_bytes(&mut message, &body)?;
        // Checked after joining the waiting callers, so a connection that breaks now still ends the wait.
        if self.is_closed() || self.requests.send(message).is_err() {
            bail!(said!("The connection is closed"));
        }
        let answer = answer.await.map_err(|_| anyhow!(said!("The server closed the connection")))??;
        if answer.opcode == opcode::ERROR {
            let mut body = Reader(&answer.body);
            let _code = body.i32()?;
            bail!("{}", body.string()?);
        }
        Ok(answer)
    }
}

impl Shared {
    fn waiting(&self) -> MutexGuard<'_, HashMap<u16, oneshot::Sender<Result<Answer>>>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

async fn write_requests(
    stream: WriteHalf<impl AsyncRead + AsyncWrite>,
    mut queue: mpsc::UnboundedReceiver<Vec<u8>>,
) {
    let mut stream = std::pin::pin!(stream);
    while let Some(message) = queue.recv().await {
        if stream.write_all(&message).await.is_err() || stream.flush().await.is_err() {
            return;
        }
    }
    // Makes the server hang up, which ends the reading task too.
    let _ = stream.shutdown().await;
}

async fn read_answers(mut stream: impl AsyncRead + Unpin, shared: &Shared) -> Result<()> {
    loop {
        let mut header = [0; HEADER_BYTES];
        stream.read_exact(&mut header).await?;
        let [_version, flags, stream_high, stream_low, opcode, length @ ..] = header;
        let length = u32::from_be_bytes(length) as usize;
        let answer = if length > MAX_ANSWER_BYTES {
            tokio::io::copy(&mut (&mut stream).take(length as u64), &mut tokio::io::sink()).await?;
            Err(AnswerTooLarge.into())
        } else {
            let mut body = vec![0; length];
            stream.read_exact(&mut body).await?;
            without_warnings(flags, body).map(|body| Answer { opcode, body })
        };
        let caller = shared.waiting().remove(&u16::from_be_bytes([stream_high, stream_low]));
        if let Some(caller) = caller {
            // Fails when the caller stopped waiting, which is fine.
            let _ = caller.send(answer);
        }
    }
}

/// The server puts its warnings in front of the answer.
fn without_warnings(flags: u8, body: Vec<u8>) -> Result<Vec<u8>> {
    if flags & HAS_WARNINGS == 0 {
        return Ok(body);
    }
    let mut rest = Reader(&body);
    for _ in 0..rest.u16()? {
        rest.string()?;
    }
    Ok(rest.0.to_vec())
}

fn put_bytes(message: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    message.extend(i32::try_from(bytes.len()).context(said!("This is too long to send"))?.to_be_bytes());
    message.extend(bytes);
    Ok(())
}

fn put_string(message: &mut Vec<u8>, text: &str) -> Result<()> {
    message.extend(u16::try_from(text.len()).context(said!("This is too long to send"))?.to_be_bytes());
    message.extend(text.as_bytes());
    Ok(())
}

/// Takes values from the front of a message.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let (taken, rest) =
            self.0.split_at_checked(count).context(said!("The server's answer ends too early"))?;
        self.0 = rest;
        Ok(taken)
    }

    fn array<const LENGTH: usize>(&mut self) -> Result<[u8; LENGTH]> {
        Ok(self.take(LENGTH)?.try_into()?)
    }

    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.array()?))
    }

    fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_be_bytes(self.array()?))
    }

    fn string(&mut self) -> Result<String> {
        let length = self.u16()?;
        Ok(String::from_utf8_lossy(self.take(length.into())?).into_owned())
    }

    /// None is null, which has a negative length.
    fn bytes(&mut self) -> Result<Option<&'a [u8]>> {
        usize::try_from(self.i32()?).ok().map(|length| self.take(length)).transpose()
    }

    /// A signed number that is shorter the closer it is to zero, only used in durations.
    fn variable_int(&mut self) -> Result<i64> {
        let [first] = self.array()?;
        let extra_bytes = first.leading_ones() as usize;
        let mut value = u64::from(first) & (0xFF_u64 >> extra_bytes);
        for byte in self.take(extra_bytes)? {
            value = value << 8 | u64::from(*byte);
        }
        Ok((value >> 1) as i64 ^ -((value & 1) as i64))
    }
}

fn read_result(body: &[u8]) -> Result<Rows> {
    const ROWS: i32 = 2;
    const SHARES_TABLE: i32 = 0x01;
    const HAS_MORE_PAGES: i32 = 0x02;
    let mut body = Reader(body);
    if body.i32()? != ROWS {
        return Ok(Rows::default());
    }
    let flags = body.i32()?;
    let column_count = body.i32()?;
    let paging_state = if flags & HAS_MORE_PAGES != 0 { body.bytes()?.map(<[u8]>::to_vec) } else { None };
    let skip_table = |body: &mut Reader| -> Result<()> {
        body.string()?;
        body.string()?;
        Ok(())
    };
    let shares_table = flags & SHARES_TABLE != 0;
    if shares_table {
        skip_table(&mut body)?;
    }
    let mut columns = Vec::new();
    for _ in 0..column_count {
        if !shares_table {
            skip_table(&mut body)?;
        }
        columns.push(ColumnType { name: body.string()?, kind: Kind::read(&mut body)? });
    }
    let mut rows = Vec::new();
    for _ in 0..body.i32()? {
        let cells =
            columns.iter().map(|column| body.bytes()?.map(|bytes| column.kind.text(bytes)).transpose());
        rows.push(cells.collect::<Result<_>>()?);
    }
    Ok(Rows { columns, rows, paging_state })
}

/// The type of a value.
#[derive(Debug, PartialEq)]
enum Kind {
    Ascii,
    BigInt,
    Blob,
    Boolean,
    Counter,
    Decimal,
    Double,
    Float,
    Int,
    Timestamp,
    Uuid,
    Text,
    VarInt,
    Inet,
    Date,
    Time,
    SmallInt,
    TinyInt,
    Duration,
    List(Box<Kind>),
    Set(Box<Kind>),
    Map(Box<Kind>, Box<Kind>),
    /// The names and types of its fields.
    UserType(Vec<(String, Kind)>),
    Tuple(Vec<Kind>),
    FloatVector,
}

impl Kind {
    fn read(body: &mut Reader) -> Result<Self> {
        let boxed = |body: &mut Reader| Self::read(body).map(Box::new);
        Ok(match body.u16()? {
            0x00 => match body.string()? {
                name if name.contains(".VectorType(") && name.contains(".FloatType") => Self::FloatVector,
                _ => Self::Blob,
            },
            0x01 => Self::Ascii,
            0x02 => Self::BigInt,
            0x03 => Self::Blob,
            0x04 => Self::Boolean,
            0x05 => Self::Counter,
            0x06 => Self::Decimal,
            0x07 => Self::Double,
            0x08 => Self::Float,
            0x09 => Self::Int,
            0x0B => Self::Timestamp,
            0x0C | 0x0F => Self::Uuid,
            0x0D => Self::Text,
            0x0E => Self::VarInt,
            0x10 => Self::Inet,
            0x11 => Self::Date,
            0x12 => Self::Time,
            0x13 => Self::SmallInt,
            0x14 => Self::TinyInt,
            0x15 => Self::Duration,
            0x20 => Self::List(boxed(body)?),
            0x21 => Self::Map(boxed(body)?, boxed(body)?),
            0x22 => Self::Set(boxed(body)?),
            0x30 => {
                let (_keyspace, _name) = (body.string()?, body.string()?);
                let count = body.u16()?;
                let fields = (0..count).map(|_| Ok((body.string()?, Self::read(body)?)));
                Self::UserType(fields.collect::<Result<_>>()?)
            }
            0x31 => {
                let count = body.u16()?;
                Self::Tuple((0..count).map(|_| Self::read(body)).collect::<Result<_>>()?)
            }
            unknown => bail!(said!("The server sent the unknown type %{unknown}", unknown)),
        })
    }

    /// The value the way CQL writes it, but text without quotes.
    fn text(&self, bytes: &[u8]) -> Result<String> {
        let mut value = Reader(bytes);
        Ok(match self {
            Self::Ascii | Self::Text => String::from_utf8_lossy(bytes).into_owned(),
            Self::Blob => format!("0x{}", hex(bytes)),
            // Old tables can hold a number or date without any bytes.
            _ if bytes.is_empty() => String::new(),
            Self::BigInt | Self::Counter => i64::from_be_bytes(value.array()?).to_string(),
            Self::Boolean => (value.array()? != [0]).to_string(),
            Self::Decimal => {
                let scale = value.i32()?;
                with_decimal_point(&integer_text(value.0), scale)
            }
            Self::Double => format!("{:?}", f64::from_be_bytes(value.array()?)),
            Self::Float => format!("{:?}", f32::from_be_bytes(value.array()?)),
            Self::Int => value.i32()?.to_string(),
            Self::Timestamp => timestamp_text(i64::from_be_bytes(value.array()?)),
            Self::Uuid => uuid_text(value.array()?),
            Self::VarInt => integer_text(bytes),
            Self::Inet => match bytes.len() {
                4 => IpAddr::from(value.array::<4>()?).to_string(),
                _ => IpAddr::from(value.array::<16>()?).to_string(),
            },
            Self::Date => {
                const EPOCH: i64 = 1 << 31;
                date_text(i64::from(u32::from_be_bytes(value.array()?)) - EPOCH)
            }
            Self::Time => time_text(i64::from_be_bytes(value.array()?), 9),
            Self::SmallInt => i16::from_be_bytes(value.array()?).to_string(),
            Self::TinyInt => i8::from_be_bytes(value.array()?).to_string(),
            Self::Duration => {
                let (months, days) = (value.variable_int()?, value.variable_int()?);
                format!("{months}mo{days}d{}ns", value.variable_int()?)
            }
            Self::List(item) => format!("[{}]", items(&mut value, item)?),
            Self::Set(item) => format!("{{{}}}", items(&mut value, item)?),
            Self::Map(key, item) => {
                let count = value.i32()?;
                let pairs = (0..count).map(|_| {
                    Ok(format!("{}: {}", key.literal(value.bytes()?)?, item.literal(value.bytes()?)?))
                });
                format!("{{{}}}", pairs.collect::<Result<Vec<_>>>()?.join(", "))
            }
            Self::UserType(fields) => {
                let fields = fields
                    .iter()
                    .map(|(name, kind)| Ok(format!("{name}: {}", kind.literal(field_bytes(&mut value)?)?)));
                format!("{{{}}}", fields.collect::<Result<Vec<_>>>()?.join(", "))
            }
            Self::Tuple(kinds) => {
                let fields = kinds.iter().map(|kind| kind.literal(field_bytes(&mut value)?));
                format!("({})", fields.collect::<Result<Vec<_>>>()?.join(", "))
            }
            Self::FloatVector => {
                let numbers =
                    bytes.as_chunks().0.iter().map(|number| format!("{:?}", f32::from_be_bytes(*number)));
                format!("[{}]", numbers.collect::<Vec<_>>().join(", "))
            }
        })
    }

    /// The value inside another one, where text needs its quotes.
    fn literal(&self, bytes: Option<&[u8]>) -> Result<String> {
        let Some(bytes) = bytes else { return Ok("null".into()) };
        let text = self.text(bytes)?;
        let is_quoted =
            matches!(self, Self::Ascii | Self::Text | Self::Timestamp | Self::Date | Self::Time | Self::Inet);
        Ok(if is_quoted { format!("'{}'", text.replace('\'', "''")) } else { text })
    }
}

fn items(value: &mut Reader, kind: &Kind) -> Result<String> {
    let count = value.i32()?;
    let items = (0..count).map(|_| kind.literal(value.bytes()?));
    Ok(items.collect::<Result<Vec<_>>>()?.join(", "))
}

/// A value written before its type got a new field ends early.
fn field_bytes<'a>(value: &mut Reader<'a>) -> Result<Option<&'a [u8]>> {
    if value.0.is_empty() { Ok(None) } else { value.bytes() }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn uuid_text(bytes: [u8; 16]) -> String {
    let digits = hex(&bytes);
    [&digits[..8], &digits[8..12], &digits[12..16], &digits[16..20], &digits[20..]].join("-")
}

/// A signed number of any length, highest byte first.
fn integer_text(bytes: &[u8]) -> String {
    const CHUNK: u64 = 1_000_000_000;
    let is_negative = bytes.first().is_some_and(|first| *first >= 0x80);
    let mut chunks: Vec<u64> = vec![0];
    // Below zero the bytes count up from the lowest number, so the flipped bytes are one less than its size.
    let mut carry = u64::from(is_negative);
    for byte in bytes {
        let byte = if is_negative { !*byte } else { *byte };
        let mut rest = u64::from(byte);
        for chunk in &mut chunks {
            let value = *chunk * 256 + rest;
            *chunk = value % CHUNK;
            rest = value / CHUNK;
        }
        if rest > 0 {
            chunks.push(rest);
        }
    }
    for chunk in &mut chunks {
        let value = *chunk + carry;
        *chunk = value % CHUNK;
        carry = value / CHUNK;
    }
    if carry > 0 {
        chunks.push(carry);
    }
    let highest = chunks.pop().unwrap_or_default();
    let lower: String = chunks.iter().rev().map(|chunk| format!("{chunk:09}")).collect();
    format!("{}{highest}{lower}", if is_negative { "-" } else { "" })
}

fn with_decimal_point(digits: &str, scale: i32) -> String {
    let Ok(scale) = usize::try_from(scale) else { return format!("{digits}E{}", scale.unsigned_abs()) };
    if scale == 0 {
        return digits.to_owned();
    }
    let (sign, digits) = digits.strip_prefix('-').map_or(("", digits), |digits| ("-", digits));
    // A tiny number can have a scale in the millions.
    const MAX_ZEROS: usize = 40;
    if scale > digits.len() + MAX_ZEROS {
        return format!("{sign}{digits}E-{scale}");
    }
    let digits = format!("{digits:0>width$}", width = scale + 1);
    let (whole, fraction) = digits.split_at(digits.len() - scale);
    format!("{sign}{whole}.{fraction}")
}

const NANOS_PER_DAY: i64 = 24 * 60 * 60 * 1_000_000_000;

fn timestamp_text(milliseconds: i64) -> String {
    const MILLIS_PER_DAY: i64 = 24 * 60 * 60 * 1000;
    let day = milliseconds.div_euclid(MILLIS_PER_DAY);
    let nanoseconds = milliseconds.rem_euclid(MILLIS_PER_DAY) * 1_000_000;
    format!("{} {}+0000", date_text(day), time_text(nanoseconds, 3))
}

fn time_text(nanoseconds: i64, shown_digits: usize) -> String {
    let nanoseconds = nanoseconds.rem_euclid(NANOS_PER_DAY);
    let seconds = nanoseconds / 1_000_000_000;
    let fraction = format!("{:09}", nanoseconds % 1_000_000_000);
    format!(
        "{:02}:{:02}:{:02}.{}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60,
        &fraction[..shown_digits]
    )
}

/// Turns days since 1970 into a date, with the years starting in March so that the leap day comes last.
fn date_text(days_since_1970: i64) -> String {
    const DAYS_PER_ERA: i64 = 146_097;
    const YEARS_PER_ERA: i64 = 400;
    const MARCH_OF_YEAR_ZERO: i64 = 719_468;
    let days = days_since_1970 + MARCH_OF_YEAR_ZERO;
    let era = days.div_euclid(DAYS_PER_ERA);
    let day_of_era = days.rem_euclid(DAYS_PER_ERA);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let months_since_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * months_since_march + 2) / 5 + 1;
    let month = if months_since_march < 10 { months_since_march + 3 } else { months_since_march - 9 };
    let year = era * YEARS_PER_ERA + year_of_era + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads one message of the client and answers it on the same stream. Gives back what the client sent.
    async fn answer(client: &mut TcpStream, expected: u8, opcode: u8, body: &[u8]) -> Vec<u8> {
        let mut header = [0; HEADER_BYTES];
        client.read_exact(&mut header).await.unwrap();
        let [version, _flags, stream_high, stream_low, asked, length @ ..] = header;
        assert_eq!((version, asked), (REQUEST_VERSION, expected));
        let mut sent = vec![0; u32::from_be_bytes(length) as usize];
        client.read_exact(&mut sent).await.unwrap();

        let mut message = vec![0x84, 0, stream_high, stream_low, opcode];
        put_bytes(&mut message, body).unwrap();
        client.write_all(&message).await.unwrap();
        sent
    }

    #[tokio::test]
    async fn logs_in_and_reads_a_row() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut client, _) = listener.accept().await.unwrap();
            let mut authenticator = Vec::new();
            put_string(&mut authenticator, "PasswordAuthenticator").unwrap();
            answer(&mut client, opcode::STARTUP, opcode::AUTHENTICATE, &authenticator).await;
            let no_token = (-1_i32).to_be_bytes();
            let token = answer(&mut client, opcode::AUTH_RESPONSE, opcode::AUTH_SUCCESS, &no_token).await;
            assert_eq!(token[4..], *b"\0me\0secret");

            let (is_rows, shares_table, one) = (2_i32, 1_i32, 1_i32);
            let mut rows: Vec<u8> = [is_rows, shares_table, one].map(i32::to_be_bytes).concat();
            for name in ["shop", "orders", "n"] {
                put_string(&mut rows, name).unwrap();
            }
            let int_type = 0x09_u16;
            rows.extend(int_type.to_be_bytes());
            rows.extend(one.to_be_bytes());
            put_bytes(&mut rows, &7_i32.to_be_bytes()).unwrap();
            answer(&mut client, opcode::QUERY, opcode::RESULT, &rows).await;
        });

        let address = Address { host: "127.0.0.1", port, uses_tls: false };
        let login = Some(("me".to_owned(), "secret".to_owned()));
        let connection = Connection::open(address, login).await.unwrap();
        let found = connection.query("SELECT n FROM shop.orders", 10, None).await.unwrap();
        assert_eq!((found.columns[0].name.as_str(), &found.rows[0][0]), ("n", &Some("7".to_owned())));
        server.await.unwrap();
        // The server hung up, which ends the next question at once.
        assert!(connection.query("SELECT 1", 1, None).await.is_err());
        assert!(connection.is_closed());
    }

    #[test]
    fn writes_numbers_of_any_length() {
        for (bytes, expected) in [
            (&[0][..], "0"),
            (&[0xFF], "-1"),
            (&[0x80], "-128"),
            (&[0x00, 0xFF], "255"),
            (&[0xFF, 0x00], "-256"),
            (&[0x01, 0, 0, 0, 0, 0, 0, 0, 0], "18446744073709551616"),
            (&[0xFF, 0, 0, 0, 0, 0, 0, 0, 0], "-18446744073709551616"),
            (&[0x3B, 0x9A, 0xCA, 0x00], "1000000000"),
            (&[0xC4, 0x65, 0x36, 0x00], "-1000000000"),
        ] {
            assert_eq!(integer_text(bytes), expected);
        }
        let points =
            [("-5", 2, "-0.05"), ("12345", 2, "123.45"), ("7", 0, "7"), ("7", -3, "7E3"), ("1", 99, "1E-99")];
        for (digits, scale, expected) in points {
            assert_eq!(with_decimal_point(digits, scale), expected);
        }
    }

    #[test]
    fn writes_dates_around_leap_days_and_before_1970() {
        for (days, expected) in [
            (0, "1970-01-01"),
            (-1, "1969-12-31"),
            (11_016, "2000-02-29"),
            (11_017, "2000-03-01"),
            (20_811, "2026-12-24"),
            (-719_529, "-001-12-31"),
        ] {
            assert_eq!(date_text(days), expected);
        }
        assert_eq!(timestamp_text(-1), "1969-12-31 23:59:59.999+0000");
    }

    #[test]
    fn a_short_answer_is_an_error() {
        let two_rows_promised = [0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 1];
        assert!(read_result(&two_rows_promised).is_err());
        assert!(Kind::Int.text(&[1, 2]).is_err());
        assert!(Kind::List(Box::new(Kind::Int)).text(&[0, 0, 0, 9]).is_err());
    }
}
