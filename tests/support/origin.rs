use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    sync::{Arc, Mutex},
};

/// What the origin read of a request.
pub(crate) struct Asked {
    pub(crate) method: String,
    /// The path, with its query.
    pub(crate) path: String,
    /// The value of `if-none-match`.
    pub(crate) condition: Option<String>,
    pub(crate) gzip: bool,
    pub(crate) authorization: Option<String>,
    pub(crate) fields: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
    /// The connection, which takes the answer, so an answer can see the client close it first.
    pub(crate) stream: TcpStream,
}

/// An answer: the status, each field after `content-length`, and the body.
pub(crate) type Answer = (u16, Vec<(String, String)>, Vec<u8>);

/// A loopback HTTP/1.1 origin that `answer` answers: its URL and its log. Each line of the log holds the method other
/// than `GET`, the path, `?` for a conditional request, and the status.
pub(crate) fn origin(answer: impl Fn(&Asked) -> Answer + Send + Sync + 'static) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let log = Arc::new(Mutex::new(Vec::new()));
    let (shared, answer) = (Arc::clone(&log), Arc::new(answer));
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (log, answer) = (Arc::clone(&shared), Arc::clone(&answer));
            std::thread::spawn(move || {
                // An answer goes out in two writes. With Nagle's algorithm, Linux holds the second write until the
                // client acknowledges the first, and the client delays that acknowledgement by 40 ms.
                stream.set_nodelay(true).unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let mut words = line.split(' ');
                    let method = words.next().unwrap_or_default().to_owned();
                    let path = words.next().unwrap_or_default().to_owned();
                    let mut asked = Asked {
                        method,
                        path,
                        condition: None,
                        gzip: false,
                        authorization: None,
                        fields: Vec::new(),
                        body: Vec::new(),
                        stream: stream.try_clone().unwrap(),
                    };
                    let mut length = 0;
                    loop {
                        let mut field = String::new();
                        reader.read_line(&mut field).unwrap();
                        let field = field.trim_end();
                        if let Some((name, value)) = field.split_once(": ") {
                            asked.fields.push((name.to_ascii_lowercase(), value.to_owned()));
                        }
                        if let Some((name, value)) = field.split_once(": ")
                            && name.eq_ignore_ascii_case("authorization")
                        {
                            asked.authorization = Some(value.to_owned());
                        }
                        let field = field.to_ascii_lowercase();
                        if field.is_empty() {
                            break;
                        }
                        if let Some(tag) = field.strip_prefix("if-none-match: ") {
                            asked.condition = Some(tag.to_owned());
                        }
                        asked.gzip |= field == "accept-encoding: gzip";
                        if let Some(value) = field.strip_prefix("content-length: ") {
                            length = value.parse().unwrap();
                        }
                    }
                    asked.body = vec![0; length];
                    if reader.read_exact(&mut asked.body).is_err() {
                        return;
                    }
                    let (status, fields, body) = answer(&asked);
                    let fields: String = (fields.iter())
                        .map(|(name, value)| format!("{name}: {value}\r\n"))
                        .collect();
                    let head = format!("HTTP/1.1 {status} X\r\ncontent-length: {}\r\n{fields}\r\n", body.len());
                    let mark = if asked.condition.is_some() { "?" } else { "" };
                    let method = match asked.method.as_str() {
                        "GET" => String::new(),
                        method => format!("{method} "),
                    };
                    log.lock()
                        .unwrap()
                        .push(format!("{method}{}{mark} {status}", asked.path));
                    let mut stream = &asked.stream;
                    if stream
                        .write_all(head.as_bytes())
                        .and_then(|()| stream.write_all(&body))
                        .is_err()
                    {
                        return;
                    }
                }
            });
        }
    });
    (url, log)
}

/// The lines of `log` since the last call, sorted.
pub(crate) fn taken(log: &Mutex<Vec<String>>) -> Vec<String> {
    let mut lines = std::mem::take(&mut *log.lock().unwrap());
    lines.sort();
    lines
}
