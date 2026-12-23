use std::io;

/// Why a native link could not open.
#[derive(Debug, thiserror::Error)]
pub enum MediumError {
    #[error(transparent)]
    Io(#[from] io::Error),

    #[error("USB: {0}")]
    Usb(#[from] nusb::Error),

    #[error("USB control transfer: {0}")]
    UsbTransfer(#[from] nusb::transfer::TransferError),

    #[error("Bluetooth: {0}")]
    Bluetooth(#[from] bluer::Error),

    #[error("no attached Android device speaks the accessory protocol")]
    NoAccessoryCapableDevice,

    #[error("the device did not come back in accessory mode in time")]
    AccessoryDidNotReturn,

    #[error("no permission to open the USB accessory; install this udev rule:\n{rule}")]
    AccessoryPermissionDenied { rule: String },

    #[error("the accessory interface has no bulk {direction} endpoint")]
    MissingBulkEndpoint { direction: &'static str },

    #[error("the CrownLink app on the phone did not open the USB accessory in time")]
    PhoneDidNotStartSession,

    #[error("BlueZ closed the profile before a connection arrived")]
    ProfileClosed,
}
