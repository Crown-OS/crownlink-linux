/// The strings a USB host sends to put an Android device into accessory mode.
///
/// Android starts the app whose `res/xml/crownlink_accessory_filter.xml` matches the
/// manufacturer, the model and the version. When they do not match, nothing starts and no end
/// reports an error, so a test compares them with the Android resource. They are different
/// from the fileshare strings, so Android does not ask which of the two apps to open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccessoryIdentity<'a> {
    pub manufacturer: &'a str,
    pub model: &'a str,
    pub description: &'a str,
    pub version: &'a str,
    pub uri: &'a str,
    /// Tells two hosts apart on the phone. Android does not filter on it.
    pub serial: &'a str,
}

pub const CROWNLINK_ACCESSORY: AccessoryIdentity<'static> = AccessoryIdentity {
    manufacturer: "CrownOS",
    model: "CrownLink",
    description: "CrownLink device link",
    version: "1",
    uri: "https://crownos.io/crownlink",
    serial: "crownlink",
};

impl AccessoryIdentity<'_> {
    /// The strings in the order of the accessory protocol string indexes.
    pub const fn ordered(&self) -> [&str; 6] {
        [
            self.manufacturer,
            self.model,
            self.description,
            self.version,
            self.uri,
            self.serial,
        ]
    }
}

/// Google's vendor id, which every device in accessory mode reports.
pub const ACCESSORY_VENDOR_ID: u16 = 0x18D1;
pub const ACCESSORY_PRODUCT_ID: u16 = 0x2D00;
/// Accessory mode with adb kept, which a developer phone reports.
pub const ACCESSORY_WITH_ADB_PRODUCT_ID: u16 = 0x2D01;

pub const fn is_accessory(vendor_id: u16, product_id: u16) -> bool {
    vendor_id == ACCESSORY_VENDOR_ID
        && (product_id == ACCESSORY_PRODUCT_ID || product_id == ACCESSORY_WITH_ADB_PRODUCT_ID)
}

/// The class, subclass and protocol of the adb interface.
pub const ADB_INTERFACE: (u8, u8, u8) = (0xFF, 0x42, 0x01);
/// The class, subclass and protocol of the PTP (photo transfer) interface.
pub const PTP_INTERFACE: (u8, u8, u8) = (0x06, 0x01, 0x01);
/// The class, subclass and protocol of the Android MTP (file transfer) interface. Many other
/// vendor devices use the same generic code.
pub const MTP_INTERFACE: (u8, u8, u8) = (0xFF, 0xFF, 0x00);
/// The interfaces that an Android phone shows. A phone that only charges can show none.
pub const ANDROID_INTERFACES: [(u8, u8, u8); 3] = [ADB_INTERFACE, PTP_INTERFACE, MTP_INTERFACE];

/// The udev rule that lets the seat user open the accessory without root.
///
/// The switch to accessory mode first opens the phone under its own vendor id, so the rule
/// also opens a device with an adb or PTP interface. The MTP code is too generic for a rule,
/// so a phone in file transfer mode or in charge mode needs the `android-udev` package.
pub fn udev_rule() -> String {
    let interface_rule = |(class, subclass, protocol): (u8, u8, u8)| {
        format!(
            "SUBSYSTEM==\"usb\", ENV{{DEVTYPE}}==\"usb_device\", \
             ENV{{ID_USB_INTERFACES}}==\"*:{class:02x}{subclass:02x}{protocol:02x}:*\", \
             MODE=\"0660\", TAG+=\"uaccess\"\n"
        )
    };
    format!(
        "# /etc/udev/rules.d/70-crownlink-accessory.rules\n\
         SUBSYSTEM==\"usb\", ATTR{{idVendor}}==\"{ACCESSORY_VENDOR_ID:04x}\", \
         ATTR{{idProduct}}==\"{ACCESSORY_PRODUCT_ID:04x}\", MODE=\"0660\", TAG+=\"uaccess\"\n\
         SUBSYSTEM==\"usb\", ATTR{{idVendor}}==\"{ACCESSORY_VENDOR_ID:04x}\", \
         ATTR{{idProduct}}==\"{ACCESSORY_WITH_ADB_PRODUCT_ID:04x}\", MODE=\"0660\", TAG+=\"uaccess\"\n\
         {}{}\
         # A phone in file transfer or charge mode also needs the android-udev package.\n\
         # then: sudo udevadm control --reload-rules && sudo udevadm trigger\n",
        interface_rule(ADB_INTERFACE),
        interface_rule(PTP_INTERFACE),
    )
}
