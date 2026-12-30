//! The history routes asked: one market's bars in a range, as the segments
//! that hold them and the tip after them, and a segment's bytes, held to the
//! size the range listed. What the bytes hold is their reader's to check: a
//! segment's hash covers what they decompress to, which the
//! [protocol](crate::protocol::segments) says how to read.

use super::{ClientError, RemoteClient};
use crate::protocol::segments::{CandleRange, CandleRangeQuery, SegmentEntry};

impl RemoteClient {
    /// One market's bars whose open times lie in `query`'s range, as the
    /// segments that hold them and the tip after them. An answer for
    /// another market or another range than the one asked for is refused:
    /// its bars would be taken for the market's.
    pub async fn candles(&self, query: &CandleRangeQuery) -> Result<CandleRange, ClientError> {
        let address = self.route("candles");
        let range: CandleRange = self
            .patiently(|| self.http.get(address.clone()).query(query))
            .await?;
        let same_market = range.exchange == query.exchange
            && range.symbol == query.symbol
            && range.interval == query.interval
            && query
                .category
                .as_ref()
                .is_none_or(|category| *category == range.category);
        if !same_market {
            return Err(ClientError::NotQuantForge {
                url: self.shown.clone(),
                what: format!(
                    "answered a query for the bars of {} {} {} with those of {} {} {} {}",
                    query.exchange,
                    query.symbol,
                    query.interval,
                    range.exchange,
                    range.category,
                    range.symbol,
                    range.interval
                ),
            });
        }
        if (range.start_open_ms, range.end_open_ms) != (query.start_open_ms, query.end_open_ms) {
            return Err(ClientError::NotQuantForge {
                url: self.shown.clone(),
                what: format!(
                    "answered a query for the bars that open from {} to {} with those from {} to {}",
                    query.start_open_ms, query.end_open_ms, range.start_open_ms, range.end_open_ms
                ),
            });
        }
        Ok(range)
    }

    /// The bytes of the segment `entry` names, as the server stores them:
    /// one zstd frame, of the size the entry lists, or the download is
    /// refused as damaged. Its payload's hash is checked by whoever
    /// decompresses it.
    pub async fn segment(&self, entry: &SegmentEntry) -> Result<Vec<u8>, ClientError> {
        let address = self.route(&format!("segments/{}", entry.hash));
        let response = self
            .send_patiently(|| self.http.get(address.clone()))
            .await?;
        let bytes = self.bytes(response).await?;
        let size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if size != entry.size_bytes {
            return Err(self.damaged(format!(
                "segment {} as {size} bytes, where the range lists {} bytes",
                entry.hash, entry.size_bytes
            )));
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests;
