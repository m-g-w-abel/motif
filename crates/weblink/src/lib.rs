//! A browser page's link to an engine over iroh (#336): the guest page on
//! a static host (GitHub Pages) dials the jam's host through its relay
//! (browsers have no UDP, so always relayed) and opens bi streams, each
//! starting with the session secret, then carrying plain HTTP as the
//! tunnel does (`crates/server/src/tunnel.rs`). The page speaks HTTP and
//! WebSocket over them itself (`apps/ui/src/lib/weblink.ts`).
//!
//! Only the `wasm32` build has anything in it: `scripts/build-web.sh`.

/// [`net::Alpn::Jam`]: `net` doesn't build for wasm, so it is repeated here.
pub const JAM_ALPN: &[u8] = b"motif/jam/1";

#[cfg(target_family = "wasm")]
mod web {
    use std::{cell::RefCell, rc::Rc};

    use iroh::{
        Endpoint, EndpointAddr, RelayMode, RelayUrl,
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

    /// A connection to an engine; every stream proves the secret first.
    #[wasm_bindgen]
    pub struct Link {
        endpoint: Endpoint,
        conn: Connection,
        secret: String,
    }

    #[wasm_bindgen]
    impl Link {
        /// Dials the jam's host with `key` through `relay` (the ticket's),
        /// which this page's endpoint also uses as its own, so both ways
        /// go through the host's relay (its own one, if set).
        pub async fn dial(key: String, relay: String, secret: String) -> Result<Link, JsValue> {
            let relay: RelayUrl = relay.parse().map_err(err)?;
            let endpoint = Endpoint::builder(presets::Minimal)
                .relay_mode(RelayMode::custom([relay.clone()]))
                .bind()
                .await
                .map_err(err)?;
            let addr = EndpointAddr::new(key.parse().map_err(err)?).with_relay_url(relay);
            let conn = endpoint.connect(addr, crate::JAM_ALPN).await.map_err(err)?;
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
                send.write_all(secret.as_bytes()).await.map_err(err)?;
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
    fn dials_the_jam_alpn() {
        assert_eq!(super::JAM_ALPN, net::Alpn::Jam.bytes());
    }
}
