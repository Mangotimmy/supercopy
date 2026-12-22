//! Passive discovery only. A beacon identifies a candidate, never an authenticated peer.
use std::collections::HashSet;
use std::sync::Mutex;

pub(super) struct P2pPeer {
    pub id: String,
    pub name: String,
}

use windows::core::Result;
use windows::Devices::Bluetooth::Advertisement::*;
use windows::Foundation::{EventRegistrationToken, TypedEventHandler};
use windows::Storage::Streams::{DataReader, DataWriter, IBuffer};

// Microsoft's BLE example uses 0xFFFE for development. Production distributors
// can provide their assigned SIG company number at compile time.
fn company_id() -> u16 {
    option_env!("SUPERCOPY_BLE_COMPANY_ID")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0xfffe)
}

pub(super) fn payload(fingerprint: [u8; 6], nickname: &str) -> Vec<u8> {
    let mut value = vec![b'S', b'C', 1, 3];
    value.extend_from_slice(&fingerprint);
    for c in nickname.chars().filter(|c| !c.is_control()) {
        if value.len() + c.len_utf8() > 22 {
            break;
        }
        value.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
    }
    value
}

pub(super) fn parse(value: &[u8]) -> Option<P2pPeer> {
    if !(10..=22).contains(&value.len()) || value[..3] != *b"SC\x01" || value[3] != 3 {
        return None;
    }
    let name = std::str::from_utf8(&value[10..]).ok()?.trim();
    if name.chars().any(char::is_control) {
        return None;
    }
    let id = value[4..10]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    Some(P2pPeer {
        name: if name.is_empty() {
            format!("SC-{id}")
        } else {
            name.to_owned()
        },
        id,
    })
}

pub(super) fn buffer(data: &[u8]) -> Result<IBuffer> {
    let writer = DataWriter::new()?;
    writer.WriteBytes(data)?;
    writer.DetachBuffer()
}

pub(super) fn read(data: IBuffer, max: u32) -> Result<Vec<u8>> {
    let reader = DataReader::FromBuffer(&data)?;
    let len = reader.UnconsumedBufferLength()?;
    if len > max {
        return Ok(Vec::new());
    }
    let mut value = vec![0; len as usize];
    reader.ReadBytes(&mut value)?;
    Ok(value)
}

pub(super) struct Publisher(BluetoothLEAdvertisementPublisher);
impl Publisher {
    pub(super) fn start(payload: &[u8]) -> Result<Self> {
        let publisher = Self(BluetoothLEAdvertisementPublisher::new()?);
        let section = BluetoothLEManufacturerData::Create(company_id(), &buffer(payload)?)?;
        publisher
            .0
            .Advertisement()?
            .ManufacturerData()?
            .Append(&section)?;
        publisher.0.Start()?;
        Ok(publisher)
    }
}
impl Drop for Publisher {
    fn drop(&mut self) {
        let _ = self.0.Stop();
    }
}

pub(super) struct Watcher(BluetoothLEAdvertisementWatcher, EventRegistrationToken);
impl Watcher {
    pub(super) fn start(on_peer: impl Fn(P2pPeer) + Send + Sync + 'static) -> Result<Self> {
        let seen = Mutex::new(HashSet::new());
        let watcher = BluetoothLEAdvertisementWatcher::new()?;
        watcher.SetScanningMode(BluetoothLEScanningMode::Passive)?;
        let token = watcher.Received(&TypedEventHandler::<
            BluetoothLEAdvertisementWatcher,
            BluetoothLEAdvertisementReceivedEventArgs,
        >::new(move |_, args| {
            if let Some(args) = args {
                let data = args.Advertisement()?.ManufacturerData()?;
                for i in 0..data.Size()? {
                    let section = data.GetAt(i)?;
                    if section.CompanyId()? != company_id() {
                        continue;
                    }
                    if let Some(peer) = parse(&read(section.Data()?, 22)?) {
                        let novel = seen.lock().ok().is_some_and(|mut seen| {
                            seen.len() < 64 && seen.insert(peer.id.clone())
                        });
                        if novel {
                            on_peer(peer);
                        }
                    }
                }
            }
            Ok(())
        }))?;
        let controller = Self(watcher, token);
        controller.0.Start()?;
        Ok(controller)
    }
}
impl Drop for Watcher {
    fn drop(&mut self) {
        let _ = self.0.RemoveReceived(self.1);
        let _ = self.0.Stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn short_unicode_names_and_invalid_advertisements() {
        let bytes = payload([1, 2, 3, 4, 5, 6], "桌上型電腦");
        assert_eq!(bytes.len(), 22);
        let peer = parse(&bytes).unwrap();
        assert_eq!(peer.id, "010203040506");
        assert_eq!(peer.name, "桌上型電");
        assert!(parse(&bytes[..9]).is_none());
        assert!(parse(&bytes[..21]).is_none());
        for index in [0, 1, 2, 3] {
            let mut bad = bytes.clone();
            bad[index] = 0;
            assert!(parse(&bad).is_none());
        }
    }
}
