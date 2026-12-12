//! A browser page's link to an engine over iroh (#336): the guest page on
//! a static host (GitHub Pages) dials the jam's host through its relay
//! (browsers have no UDP, so always relayed) and opens bi streams, each
//! starting with the session secret, then carrying plain HTTP as the
//! tunnel does; a paired browser away from home (#337) dials its own
//! engine the same way, as itself and without a secret (`crates/server/src/tunnel.rs`). The page speaks HTTP and
//! WebSocket over them itself (`apps/ui/src/lib/weblink.ts`).
//!
//! Only the `wasm32` build has anything in it: `scripts/build-web.sh`.

/// [`net::Alpn::Jam`]: `net` doesn't build for wasm, so it is repeated here.
pub const JAM_ALPN: &[u8] = b"motif/jam/1";
/// [`net::Alpn::Remote`], for a paired browser away from home (#337).
pub const REMOTE_ALPN: &[u8] = b"motif/remote/1";

#[cfg(target_family = "wasm")]
mod web {
    use std::{cell::RefCell, rc::Rc};

    use iroh::{
        Endpoint, EndpointAddr, RelayMode, RelayUrl, SecretKey,
        endpoint::{Connection, RecvStream, SendStream, presets},
    };
    use js_sys::{Promise, Uint8Array};
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::future_to_promise;

    /// Bytes read at most at once.
    const CHUNK: usize = 64 * 1024;

    fn err(e: impl std::fmt::Display) -> JsValue {
        JsError::new(&e.to_string()).into()
    }

    /// A connection to an engine; for a jam, every stream proves the secret first.
    #[wasm_bindgen]
    pub struct Link {
        endpoint: Endpoint,
        conn: Connection,
        secret: String,
    }

    fn parse_identity(identity: &str) -> Result<SecretKey, JsValue> {
        let bytes: Vec<u8> = (0..identity.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(identity.get(i..i + 2).unwrap_or(""), 16))
            .collect::<Result<_, _>>()
            .map_err(err)?;
        let bytes: [u8; 32] = bytes.try_into().map_err(|_| err("bad identity"))?;
        Ok(SecretKey::from_bytes(&bytes))
    }

    #[wasm_bindgen]
    impl Link {
        /// Dials the jam's host with `key` through `relay` (the ticket's),
        /// which this page's endpoint also uses as its own, so both ways
        /// go through the host's relay (its own one, if set).
        /// `identity` (hex) is this browser's iroh secret, the same on every
        /// visit, so the host's Block holds.
        pub async fn dial(
            key: String,
            relay: String,
            secret: String,
            identity: String,
        ) -> Result<Link, JsValue> {
            let identity = Some(parse_identity(&identity)?);
            Self::connect(key, relay, identity, crate::JAM_ALPN, secret).await
        }

        /// Dials the engine with `key` through its `relay` as the paired
        /// browser with iroh secret `identity` (hex), to control it from away.
        pub async fn remote(key: String, relay: String, identity: String) -> Result<Link, JsValue> {
            let identity = parse_identity(&identity)?;
            Self::connect(
                key,
                relay,
                Some(identity),
                crate::REMOTE_ALPN,
                String::new(),
            )
            .await
        }

        async fn connect(
            key: String,
            relay: String,
            identity: Option<SecretKey>,
            alpn: &[u8],
            secret: String,
        ) -> Result<Link, JsValue> {
            let relay: RelayUrl = relay.parse().map_err(err)?;
            let mut builder =
                Endpoint::builder(presets::Minimal).relay_mode(RelayMode::custom([relay.clone()]));
            if let Some(identity) = identity {
                builder = builder.secret_key(identity);
            }
            let endpoint = builder.bind().await.map_err(err)?;
            let addr = EndpointAddr::new(key.parse().map_err(err)?).with_relay_url(relay);
            let conn = endpoint.connect(addr, alpn).await.map_err(err)?;
            Ok(Link {
                endpoint,
                conn,
                secret,
            })
        }

        /// A new stream, as a TCP connection is on the LAN.
        pub fn open(&self) -> Promise {
            let (conn, secret) = (self.conn.clone(), self.secret.clone());
            future_to_promise(async move {
                let (mut send, recv) = conn.open_bi().await.map_err(err)?;
                if !secret.is_empty() {
                    send.write_all(secret.as_bytes()).await.map_err(err)?;
                }
                Ok(Stream {
                    send: Rc::new(RefCell::new(Some(send))),
                    recv: Rc::new(RefCell::new(Some(recv))),
                }
                .into())
            })
        }

        /// Why it closed, or `undefined` while open.
        pub fn closed(&self) -> Option<String> {
            self.conn.close_reason().map(|r| r.to_string())
        }

        /// Closes the connection and the endpoint.
        pub fn close(&self) -> Promise {
            self.conn.close(0u32.into(), b"left");
            let endpoint = self.endpoint.clone();
            future_to_promise(async move {
                endpoint.close().await;
                Ok(JsValue::UNDEFINED)
            })
        }
    }

    /// One bi stream. One read and one write at a time: each half is
    /// taken while in use, and a second call meanwhile fails.
    #[wasm_bindgen]
    pub struct Stream {
        send: Rc<RefCell<Option<SendStream>>>,
        recv: Rc<RefCell<Option<RecvStream>>>,
    }

    #[wasm_bindgen]
    impl Stream {
        /// Sends all of `data`.
        pub fn write(&self, data: Vec<u8>) -> Promise {
            let half = self.send.clone();
            future_to_promise(async move {
                let mut send = half
                    .borrow_mut()
                    .take()
                    .ok_or_else(|| err("busy or closed"))?;
                let wrote = send.write_all(&data).await;
                half.borrow_mut().replace(send);
                wrote.map_err(err)?;
                Ok(JsValue::UNDEFINED)
            })
        }

        /// The next bytes that came, or `undefined` at the end.
        pub fn read(&self) -> Promise {
            let half = self.recv.clone();
            future_to_promise(async move {
                let mut recv = half
                    .borrow_mut()
                    .take()
                    .ok_or_else(|| err("busy or closed"))?;
                let read = recv.read_chunk(CHUNK).await;
                half.borrow_mut().replace(recv);
                Ok(match read.map_err(err)? {
                    Some(chunk) => Uint8Array::from(&chunk[..]).into(),
                    None => JsValue::UNDEFINED,
                })
            })
        }

        /// Ends both halves: no more writes, and reads are dropped.
        pub fn close(&self) {
            if let Some(mut send) = self.send.borrow_mut().take() {
                let _ = send.finish();
            }
            if let Some(mut recv) = self.recv.borrow_mut().take() {
                let _ = recv.stop(0u32.into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn dials_the_jam_and_remote_alpns() {
        assert_eq!(super::JAM_ALPN, net::Alpn::Jam.bytes());
        assert_eq!(super::REMOTE_ALPN, net::Alpn::Remote.bytes());
    }
}
