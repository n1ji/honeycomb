//! Honeycomb's test for RUSTSEC-2026-0724: header fields and flags that zbus doesn't know are
//! ignored, and don't end the connection.

use std::{io::Write, net::TcpListener, time::Duration};

use futures_lite::{StreamExt, future};
use zbus::{
    Guid, Message, MessageStream,
    connection::Builder,
    zvariant::{
        Endian,
        serialized::{Context, Data},
    },
};

const KNOWN: u8 = 0;

/// A little-endian signal `m` of interface `a.b` from `/`, with `flags`, and with `extra` as the
/// bytes of one more field, before the known ones or after them.
fn signal(flags: u8, extra: &[u8], first: bool) -> Vec<u8> {
    let path = [1, 1, b'o', 0, 1, 0, 0, 0, b'/', 0].to_vec();
    let interface = [2, 1, b's', 0, 3, 0, 0, 0, b'a', b'.', b'b', 0].to_vec();
    let member = [3, 1, b's', 0, 1, 0, 0, 0, b'm', 0].to_vec();
    let mut all = vec![path, interface, member];
    if !extra.is_empty() {
        all.insert(if first { 0 } else { 3 }, extra.to_vec());
    }

    let mut fields = vec![];
    for field in all {
        fields.resize(usize::next_multiple_of(fields.len(), 8), 0);
        fields.extend(field);
    }
    let mut bytes = vec![b'l', 4, flags, 1];
    bytes.extend(0u32.to_le_bytes());
    bytes.extend(7u32.to_le_bytes());
    bytes.extend((fields.len() as u32).to_le_bytes());
    bytes.extend(fields);
    bytes.resize(bytes.len().next_multiple_of(8), 0);

    bytes
}

fn parse(bytes: Vec<u8>) -> zbus::Result<Message> {
    let data = Data::new(bytes, Context::new_dbus(Endian::Little, 0));
    // SAFETY: The bytes are only parsed.
    unsafe { Message::from_bytes(data) }
}

/// Fields that zbus doesn't know, with a value of each kind of type.
fn unknown_fields() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("byte", vec![10, 1, b'y', 0, 5]),
        ("the highest code", vec![255, 1, b'y', 0, 5]),
        ("bool", vec![10, 1, b'b', 0, 1, 0, 0, 0]),
        ("u16", vec![10, 1, b'q', 0, 1, 0]),
        ("u64", vec![10, 1, b't', 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]),
        ("string", vec![10, 1, b's', 0, 2, 0, 0, 0, b'h', b'i', 0]),
        ("path", vec![10, 1, b'o', 0, 1, 0, 0, 0, b'/', 0]),
        ("signature", vec![10, 1, b'g', 0, 1, b'u', 0]),
        // Nothing came with the message, so reading this one fails. Only Unix has them.
        #[cfg(unix)]
        ("file descriptor", vec![10, 1, b'h', 0, 9, 0, 0, 0]),
        ("variant", vec![10, 1, b'v', 0, 1, b'u', 0, 0, 1, 0, 0, 0]),
        ("bytes", vec![10, 2, b'a', b'y', 0, 0, 0, 0, 3, 0, 0, 0, 1, 2, 3]),
        // The padding before the first element is there even when there is none.
        ("no u64s", vec![10, 2, b'a', b't', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
        (
            "dictionary",
            vec![
                10, 5, b'a', b'{', b'y', b'y', b'}', 0, 2, 0, 0, 0, 0, 0, 0, 0, 1, 2,
            ],
        ),
        (
            "structure",
            vec![
                10, 4, b'(', b'y', b'u', b')', 0, 0, 1, 0, 0, 0, 2, 0, 0, 0,
            ],
        ),
    ]
}

fn check(message: &Message) {
    let header = message.header();
    assert_eq!(header.path().unwrap().as_str(), "/");
    assert_eq!(header.interface().unwrap().as_str(), "a.b");
    assert_eq!(header.member().unwrap().as_str(), "m");
}

#[test]
fn known_messages_still_parse() {
    check(&parse(signal(KNOWN, &[], false)).unwrap());
}

#[test]
fn unknown_fields_are_ignored() {
    for (name, field) in unknown_fields() {
        for first in [true, false] {
            match parse(signal(KNOWN, &field, first)) {
                Ok(message) => check(&message),
                Err(e) => panic!("{name}, first: {first}: {e}"),
            }
        }
    }
}

#[test]
fn unknown_flags_are_ignored() {
    let message = parse(signal(0x81, &[], false)).unwrap();
    check(&message);
    assert_eq!(message.primary_header().flags().bits(), 1);
}

#[test]
fn broken_fields_are_errors() {
    let mut deep = vec![10];
    for _ in 0..100 {
        deep.extend([1, b'v', 0]);
    }
    deep.extend([1, b'y', 0, 1]);
    let broken: [(&str, &[u8]); 6] = [
        ("code 0", &[0, 1, b'y', 0, 5]),
        ("no signature", &[10, 0, 0]),
        ("not a signature", &[10, 1, b'!', 0, 5]),
        ("too long", &[10, 1, b's', 0, 255, 255, 255, 255, b'h', 0]),
        ("a known field of another type", &[7, 1, b'u', 0, 1, 0, 0, 0]),
        ("too deep", &deep),
    ];
    for (name, field) in broken {
        assert!(parse(signal(KNOWN, field, false)).is_err(), "{name}");
    }

    // Cut off anywhere, it's an error, and never a panic.
    for (_, field) in unknown_fields() {
        for len in 1..field.len() {
            let _ = parse(signal(KNOWN, &field[..len], false));
        }
    }
}

/// What the advisory is about: the messages after such a one still arrive.
#[test]
fn the_connection_survives() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let mut peer = listener.accept().unwrap().0;

    let work = async {
        let connection =
            Builder::authenticated_socket(async_io::Async::new(client).unwrap(), Guid::generate())
                .unwrap()
                .p2p()
                .build()
                .await
                .unwrap();
        let mut messages = MessageStream::from(&connection);

        let mut sent = 0;
        for (_, field) in unknown_fields() {
            peer.write_all(&signal(0x80, &field, false)).unwrap();
            sent += 1;
        }
        peer.write_all(&signal(KNOWN, &[], false)).unwrap();
        for _ in 0..=sent {
            check(&messages.next().await.unwrap().unwrap());
        }
    };
    let timeout = async {
        async_io::Timer::after(Duration::from_secs(20)).await;
        panic!("the connection stopped reading");
    };
    async_io::block_on(future::or(work, timeout));
}
