//! Scratch allocations for dictionary coding. Keep neither live codec
//! state nor references to application resources in the idle list.

use super::{ContextDecoder, ContextEncoder, ContextPool, Decoder, Encoder, lock};
use crate::dictionary::{Dictionary, DictionaryError, PreparedDictionary};
use crate::{dcb, dcz};
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use std::thread;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    DczEncode,
    DcbEncode,
    DczDecode,
    DcbDecode,
}

impl Kind {
    fn encoder(self) -> bool {
        matches!(self, Self::DczEncode | Self::DcbEncode)
    }
}

#[derive(Default)]
pub(super) struct Scratch {
    idle: VecDeque<(Kind, Vec<u8>)>,
    used: usize,
}
impl Scratch {
    fn remove(&mut self, index: usize) -> Option<Vec<u8>> {
        let (_, buffer) = self.idle.remove(index)?;
        self.used -= buffer.capacity();
        Some(buffer)
    }
}

impl ContextPool {
    fn take_buffer(&self, kind: Kind) -> Vec<u8> {
        let mut scratch = lock(&self.shared.scratch);
        let found = scratch.idle.iter().rposition(|(k, _)| *k == kind);
        found.and_then(|i| scratch.remove(i)).unwrap_or_default()
    }

    pub(super) fn put_buffer(&self, kind: Kind, buffer: Vec<u8>) {
        let cap = buffer.capacity();
        let limit = self.shared.byte_limit;
        let count = self.shared.max_idle;
        if thread::panicking() || count == 0 || cap == 0 || cap > limit {
            return;
        }
        let mut retired = Vec::new();
        let mut scratch = lock(&self.shared.scratch);
        let mut same = scratch
            .idle
            .iter()
            .enumerate()
            .filter(|(_, (k, _))| k.encoder() == kind.encoder());
        if let Some((i, _)) = same.next()
            && same.count() >= count - 1
        {
            retired.push(scratch.remove(i));
        }
        while scratch.used > limit - cap {
            retired.push(scratch.remove(0));
        }
        scratch.used += cap;
        scratch.idle.push_back((kind, buffer));
        drop(scratch);
        drop(retired);
    }

    /// Bytes of idle input and history buffers for dcz and dcb together.
    #[must_use]
    pub fn dictionary_idle_bytes(&self) -> usize {
        lock(&self.shared.scratch).used
    }
}

macro_rules! checkout {
    ($module:ident,$variant:ident,$enc:ident,$dec:ident,$ek:ident,$dk:ident) => {
        impl ContextPool {
            #[doc=concat!("Borrows a streaming `", stringify!($module), "` encoder with a prepared index.")]
            pub fn $enc(&self,dictionary:PreparedDictionary,options:$module::EncodeOptions)->Result<ContextEncoder,DictionaryError>{
                let mut encoder=Box::new($module::Encoder::new(dictionary,options)?);
                encoder.reuse(self.take_buffer(Kind::$ek));
                Ok(ContextEncoder{codec:Encoder::$variant(encoder),contexts:self.clone()})
            }
            #[doc=concat!("Borrows a streaming `", stringify!($module), "` decoder with fresh history.")]
            pub fn $dec(&self,dictionary:Dictionary,options:$module::DecodeOptions)->Result<ContextDecoder,DictionaryError>{
                let mut decoder=Box::new($module::Decoder::new(dictionary,options)?);
                decoder.reuse(self.take_buffer(Kind::$dk));
                Ok(ContextDecoder{codec:Some(Decoder::$variant(decoder)),contexts:self.clone()})
            }
        }
    }
}
checkout!(dcz, Dcz, dcz_encoder, dcz_decoder, DczEncode, DczDecode);
checkout!(dcb, Dcb, dcb_encoder, dcb_decoder, DcbEncode, DcbDecode);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacity_and_direction_limits() {
        let pool = ContextPool::with_dictionary_budget(1, 512);
        pool.put_buffer(Kind::DczEncode, Vec::with_capacity(128));
        pool.put_buffer(Kind::DcbEncode, Vec::with_capacity(256));
        assert_eq!(pool.dictionary_idle_bytes(), 256);
        pool.put_buffer(Kind::DczDecode, Vec::with_capacity(400));
        assert_eq!(pool.dictionary_idle_bytes(), 400);
        pool.put_buffer(Kind::DcbEncode, Vec::with_capacity(1024));
        assert_eq!(pool.dictionary_idle_bytes(), 400);
        assert_eq!(pool.take_buffer(Kind::DczDecode).capacity(), 400);
        assert_eq!(pool.dictionary_idle_bytes(), 0);
    }

    #[test]
    fn resource_and_history_are_replaced() {
        let pool = ContextPool::new(2);
        for bytes in [b"first dict", b"other dict", b"first dict"] {
            let dict = Dictionary::new(bytes).unwrap();
            let data = bytes.repeat(2000);
            for dcz in [true, false] {
                let encoder = || {
                    if dcz {
                        pool.dcz_encoder(dict.prepare(), Default::default())
                    } else {
                        pool.dcb_encoder(dict.prepare(), Default::default())
                    }
                    .unwrap()
                };
                let decoder = || {
                    if dcz {
                        pool.dcz_decoder(dict.clone(), Default::default())
                    } else {
                        pool.dcb_decoder(dict.clone(), Default::default())
                    }
                    .unwrap()
                };
                encoder().write(&data, &mut Vec::new());
                let mut enc = encoder();
                let mut out = Vec::new();
                enc.write(&data, &mut out);
                enc.finish(&mut out);
                let expected = if dcz {
                    dcz::compress(&data, bytes)
                } else {
                    dcb::compress(&data, bytes)
                };
                assert_eq!(out, expected.unwrap());
                let mut partial = decoder();
                partial.decompress(&out, &mut [0; 1024]).unwrap();
                drop(partial);
                assert!(decoder().decompress(b"bad", &mut []).is_err());
                let mut dec = decoder();
                let mut restored = vec![0; data.len()];
                dec.decompress(&out, &mut restored).unwrap();
                assert!(dec.is_done());
                assert!(restored == data);
                assert!(pool.dictionary_idle_bytes() > 0);
            }
        }
    }
}
