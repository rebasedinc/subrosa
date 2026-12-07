//! A JSON value, as the JSON reader of subrosa reads it.

#[derive(Debug, PartialEq)]
pub(crate) enum Json {
    Object(Vec<(String, Json)>),
    Array(Vec<Json>),
    Text(String),
    Number(u64),
    Bool(bool),
    Null,
}

impl Json {
    pub(crate) fn parse(text: &str) -> Self {
        let mut reader = subrosa::format::json::Reader::new(text.as_bytes()).unwrap();
        let first = reader.next_event().unwrap().unwrap();
        let value = Self::read(&mut reader, first);
        assert_eq!(reader.next_event().unwrap(), None, "{text}");
        value
    }

    fn read(reader: &mut subrosa::format::json::Reader<'_>, event: subrosa::format::json::Event<'_>) -> Self {
        use subrosa::format::json::Event;
        match event {
            Event::ObjectStart => {
                let mut members = Vec::new();
                while let Some(Event::Key(key)) = reader.next_event().unwrap() {
                    let next = reader.next_event().unwrap().unwrap();
                    members.push((key.decode().into_owned(), Self::read(reader, next)));
                }
                Self::Object(members)
            }
            Event::ArrayStart => {
                let mut items = Vec::new();
                loop {
                    match reader.next_event().unwrap().unwrap() {
                        Event::ArrayEnd => return Self::Array(items),
                        next => items.push(Self::read(reader, next)),
                    }
                }
            }
            Event::Str(text) => Self::Text(text.decode().into_owned()),
            Event::Number(number) => Self::Number(number.as_u64().unwrap()),
            Event::Bool(value) => Self::Bool(value),
            Event::Null => Self::Null,
            other => panic!("unexpected {other:?}"),
        }
    }

    /// The member `key` of an object, else `Null`.
    pub(crate) fn get(&self, key: &str) -> &Self {
        let Self::Object(members) = self else {
            return &Self::Null;
        };
        (members.iter().find(|(name, _)| name == key)).map_or(&Self::Null, |(_, value)| value)
    }

    pub(crate) fn text(&self) -> &str {
        match self {
            Self::Text(text) => text,
            _ => "",
        }
    }

    pub(crate) fn items(&self) -> &[Self] {
        match self {
            Self::Array(items) => items,
            _ => &[],
        }
    }

    pub(crate) fn texts(&self) -> Vec<&str> {
        self.items().iter().map(Self::text).collect()
    }
}
