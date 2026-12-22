//! Optional Windows 10+ BLE Fast Initiation (`0xFE2C`) wake beacon for Android Quick Share.
//!
//! Guarded by `crate::p2p::wireless_available()` so Windows 7 SP1 never calls WinRT APIs.

use windows::Devices::Bluetooth::Advertisement::{
    BluetoothLEAdvertisementDataSection, BluetoothLEAdvertisementPublisher,
};
use windows::Storage::Streams::DataWriter;

/// GAP AD Type `0x16`: Service Data - 16-bit UUID.
const GAP_AD_TYPE_SERVICE_DATA_16: u8 = 0x16;

/// Google Nearby Fast Initiation BLE payload (`0xFE2C` little-endian + Nearby Share trigger bytes).
pub fn fast_initiation_service_data() -> [u8; 12] {
    [
        0x2C, 0xFE, // 16-bit UUID 0xFE2C (little-endian)
        0xFC, 0x12, 0x8E, 0x01, // Nearby Share Fast Initiation version/type (Notify)
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // Adjusted Tx power & metadata padding
    ]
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
