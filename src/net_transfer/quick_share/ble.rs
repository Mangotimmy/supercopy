//! Optional Windows 10+ BLE Fast Initiation (`0xFE2C`) wake beacon for Android Quick Share.
//!
//! Guarded by `crate::p2p::wireless_available()` so Windows 7 SP1 never calls WinRT APIs.

use windows::Devices::Bluetooth::Advertisement::{
    BluetoothLEAdvertisementDataSection, BluetoothLEAdvertisementPublisher,
};
use windows::Storage::Streams::DataWriter;

use crate::core::remote::ssh::cng::random_bytes;

/// GAP AD Type `0x16`: Service Data - 16-bit UUID.
const GAP_AD_TYPE_SERVICE_DATA_16: u8 = 0x16;

/// Google Nearby Fast Initiation BLE payload (`0xFE2C` little-endian + 24-byte Nearby Share
/// Fast Initiation service data: `FC 12 8E 01 42` + 9 zero bytes + 10 random ephemeral bytes).
pub fn fast_initiation_service_data() -> [u8; 26] {
    let mut out = [0u8; 26];
    out[0] = 0x2C; // 16-bit UUID 0xFE2C (little-endian)
    out[1] = 0xFE;
    out[2] = 0xFC; // Google Nearby Fast Initiation magic header
    out[3] = 0x12;
    out[4] = 0x8E;
    out[5] = 0x01; // Version / Notify trigger
    out[6] = 0x42; // Fast Initiation type (0x42)
    // out[7..16] remain zero-padded reserved bytes
    let _ = random_bytes(&mut out[16..26]);
    out
}

/// Active WinRT BLE `0xFE2C` wake beacon; stops broadcasting automatically when dropped.
pub struct QuickShareBleWake(BluetoothLEAdvertisementPublisher);

impl QuickShareBleWake {
    /// Starts broadcasting the Android Quick Share Fast Initiation BLE packet on Win10+.
    /// Returns `Err` gracefully on Win7 or when Bluetooth LE advertising is unavailable.
    pub fn start() -> Result<Self, String> {
        if !crate::p2p::wireless_available() {
            return Err("BLE Fast Initiation requires Windows 10 or newer".to_owned());
        }
        let payload = fast_initiation_service_data();
        let writer = DataWriter::new().map_err(|e| format!("BLE DataWriter failed: {e}"))?;
        writer
            .WriteBytes(&payload)
            .map_err(|e| format!("BLE WriteBytes failed: {e}"))?;
        let buf = writer
            .DetachBuffer()
            .map_err(|e| format!("BLE DetachBuffer failed: {e}"))?;
        let section =
            BluetoothLEAdvertisementDataSection::Create(GAP_AD_TYPE_SERVICE_DATA_16, &buf)
                .map_err(|e| format!("BLE DataSection::Create failed: {e}"))?;
        let publisher = BluetoothLEAdvertisementPublisher::new()
            .map_err(|e| format!("BLE Publisher::new failed: {e}"))?;
        publisher
            .Advertisement()
            .map_err(|e| format!("BLE Advertisement failed: {e}"))?
            .DataSections()
            .map_err(|e| format!("BLE DataSections failed: {e}"))?
            .Append(&section)
            .map_err(|e| format!("BLE Append failed: {e}"))?;
        publisher
            .Start()
            .map_err(|e| format!("BLE Start failed: {e}"))?;
        Ok(Self(publisher))
    }
}

impl Drop for QuickShareBleWake {
    fn drop(&mut self) {
        let _ = self.0.Stop();
    }
}
