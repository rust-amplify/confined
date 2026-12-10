// SPDX-License-Identifier: Apache-2.0
//
// Written in 2019-2026 by Dr. Maxim Orlovsky <orlovsky@ubideco.org>

#![cfg(feature = "io")]

use std::error::Error as _;
use std::io::{self, Cursor, Read, Write};
#[cfg(any(unix, target_os = "wasi"))]
use std::os::fd::{AsFd, AsRawFd};
use std::thread;

use amplify_num::u24;
use confined::amplify_io::{CursorDeque, IoCounter, IoError, IoPair, NullIo, SplitIo};
use confined::io::{
    self as io_confined, ConfinedIo, ConfinedIoError, ConfinedReader, ConfinedWriter, LargeIo,
    LargeReader, LargeWriter, MediumIo, MediumReader, MediumWriter, NonEmptyIo, NonEmptyReader,
    NonEmptyWriter, SmallIo, SmallReader, SmallWriter, TinyIo, TinyReader, TinyWriter,
    UnfinishedIoError,
};
use confined::{
    Confined, ONE, TinyDeque, U8MAX, U16MAX, U24MAX, U32MAX, U40MAX, U48MAX, U56MAX, U64MAX, ZERO,
    tiny_deque,
};

#[test]
#[allow(unused_qualifications)]
fn confined_aliases_constants_errors_and_collection_bridges() {
    assert_eq!(io_confined::ZERO, ZERO);
    assert_eq!(io_confined::ONE, ONE);
    assert_eq!(io_confined::U8MAX, U8MAX);
    assert_eq!(io_confined::U16MAX, U16MAX);
    assert_eq!(io_confined::U24MAX, U24MAX);
    assert_eq!(io_confined::U32MAX, U32MAX);
    assert_eq!(io_confined::U40MAX, U40MAX);
    assert_eq!(io_confined::U48MAX, U48MAX);
    assert_eq!(io_confined::U56MAX, U56MAX);
    assert_eq!(io_confined::U64MAX, U64MAX);

    let mut tr = TinyReader::new(Cursor::new(b"tiny".as_slice()));
    let mut four = [0u8; 4];
    tr.read_exact(&mut four).unwrap();
    assert_eq!(tr.count_u8(), 4);
    let sr: SmallReader<_> = tr.widen();
    assert_eq!(sr.count_u16(), 4);
    let mr: MediumReader<_> = sr.widen();
    assert_eq!(mr.count_u24(), u24::with(4));
    let lr: LargeReader<_> = mr.widen();
    assert_eq!(lr.count_u32(), 4);
    let _ = lr.release();

    let non_empty_bytes = NonEmptyReader::<_, 8>::read_confined(Cursor::new(b"rgb")).unwrap();
    assert_eq!(non_empty_bytes.as_slice(), b"rgb");
    let non_empty_str = NonEmptyReader::<_, 8>::read_confined_string(Cursor::new("lnp")).unwrap();
    assert_eq!(non_empty_str.as_str(), "lnp");

    let direct_bytes = Confined::<Vec<u8>, 1, 8>::try_from_read(Cursor::new(b"rgb")).unwrap();
    assert_eq!(direct_bytes.as_slice(), b"rgb");
    let direct_str = Confined::<String, 1, 8>::try_from_read(Cursor::new("lnp")).unwrap();
    assert_eq!(direct_str.as_str(), "lnp");
    let direct_under = Confined::<Vec<u8>, 4, 8>::try_from_read(Cursor::new(b"ab")).unwrap_err();
    assert_eq!(
        direct_under
            .get_ref()
            .and_then(|e| e.downcast_ref::<confined::Error>())
            .copied(),
        Some(confined::Error::Undersize { len: 2, min_len: 4 })
    );
    let direct_over = Confined::<Vec<u8>, 1, 2>::try_from_read(Cursor::new(b"abc")).unwrap_err();
    assert_eq!(
        direct_over
            .get_ref()
            .and_then(|e| e.downcast_ref::<confined::Error>())
            .copied(),
        Some(confined::Error::Oversize { len: 3, max_len: 2 })
    );

    let mut tw: ConfinedWriter<Vec<u8>, ZERO, U8MAX> = TinyWriter::with_capacity(16);
    let _: ConfinedReader<NullIo, ZERO, U8MAX> = ConfinedReader::new(NullIo);
    tw.write_all(b"frame").unwrap();
    assert_eq!(tw.count_u8(), 5);
    let sw: SmallWriter<Vec<u8>> = tw.widen();
    assert_eq!(sw.count_u16(), 5);
    let mw: MediumWriter<Vec<u8>> = sw.widen();
    assert_eq!(mw.count_u24(), u24::with(5));
    let lw: LargeWriter<Vec<u8>> = mw.widen();
    assert_eq!(lw.count_u32(), 5);
    let vec_confined = lw.into_confined().unwrap();
    assert_eq!(vec_confined.as_slice(), b"frame");

    let cap_ok = NonEmptyWriter::<Vec<u8>, 16>::try_with_capacity(8).unwrap();
    let unf = cap_ok.into_confined().unwrap_err();
    assert_eq!(unf.to_string(), unf.error.to_string());
    assert!(format!("{unf:?}").contains("UnfinishedIoError"));
    assert!(unf.source().is_some());
    let (_, raw_err) = unf.into_parts();
    assert_eq!(
        confined::Error::from(raw_err),
        confined::Error::Undersize { len: 0, min_len: 1 }
    );
    let over_err = ConfinedIoError::Oversize { count: 10, max: 8 };
    assert_eq!(
        confined::Error::from(over_err),
        confined::Error::Oversize {
            len: 10,
            max_len: 8
        }
    );
    let io_err: io::Error = over_err.into();
    assert_eq!(ConfinedIoError::from_io_error(&io_err), Some(over_err));
    let amp_err: IoError = over_err.into();
    assert_eq!(amp_err.kind(), io::ErrorKind::UnexpectedEof);
}

#[test]
fn confined_deque_works_with_cursor_deque_read_only() {
    let deque: TinyDeque<u8> = tiny_deque![b'h', b'i', b'!'];
    let mut cursor = CursorDeque::new(deque);
    let mut out = [0u8; 3];
    cursor.read_exact(&mut out).unwrap();
    assert_eq!(&out, b"hi!");
}

#[test]
fn confined_io_end_to_end_framed_protocol_with_split_and_counters() {
    let (pipe_a_r, pipe_a_w) = io::pipe().unwrap();
    let (pipe_b_r, pipe_b_w) = io::pipe().unwrap();

    let client_raw = IoCounter::from_pair(pipe_b_r, pipe_a_w);
    let mut server_raw = IoPair::new(pipe_a_r, pipe_b_w);

    #[cfg(any(unix, target_os = "wasi"))]
    {
        assert!(client_raw.as_stream().as_reader().as_fd().as_raw_fd() >= 0);
        assert!(client_raw.as_stream().as_writer().as_raw_fd() >= 0);
    }

    let server_job = thread::spawn(move || {
        let mut req = [0u8; 5];
        server_raw.read_exact(&mut req).unwrap();
        assert_eq!(&req, b"HELLO");
        server_raw.write_all(b"WORLD!").unwrap();
        drop(server_raw);
    });

    let client_confined: NonEmptyIo<_, 8> = ConfinedIo::new(client_raw);
    let (mut r_half, mut w_half) = client_confined.split().unwrap();

    w_half.write_all(b"HELLO").unwrap();
    w_half.flush().unwrap();

    let mut reply = String::new();
    r_half.read_to_string(&mut reply).unwrap();
    assert_eq!(reply, "WORLD!");

    let reunited = NonEmptyIo::<IoCounter<IoPair<_, _>>, 8>::join(r_half, w_half);
    assert!(reunited.is_satisfied());
    assert_eq!(reunited.counts(), (6, 5));

    let tiny: TinyIo<_> = reunited.widen();
    assert_eq!(tiny.read_count_u8(), 6);
    assert_eq!(tiny.write_count_u8(), 5);
    let small: SmallIo<_> = tiny.widen();
    assert_eq!(small.read_count_u16(), 6);
    assert_eq!(small.write_count_u16(), 5);
    let medium: MediumIo<_> = small.widen();
    assert_eq!(medium.read_count_u24(), u24::with(6));
    assert_eq!(medium.write_count_u24(), u24::with(5));
    let large: LargeIo<_> = medium.widen();
    assert_eq!(large.read_count_u32(), 6);
    assert_eq!(large.write_count_u32(), 5);

    let counted = large.release();
    assert_eq!(counted.counts(), (6, 5));

    server_job.join().unwrap();

    let unf_sample = UnfinishedIoError {
        stream: NullIo,
        error: ConfinedIoError::Undersize { count: 0, min: 1 },
    };
    let _: io::Error = unf_sample.into();
    let _: IoError = unf_sample.into();
    let _: confined::Error = unf_sample.into();
}
