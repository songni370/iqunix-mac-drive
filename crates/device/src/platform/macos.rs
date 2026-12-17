use std::ffi::{c_char, c_void, CString};
use std::time::{Duration, Instant};

use crate::error::DeviceError;
use crate::model::{VIADevice, REPORT_SIZE, VIA_RAW_USAGE, VIA_RAW_USAGE_PAGE};
use crate::transport::Transport;

type CFAllocatorRef = *const c_void;
type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CFSetRef = *const c_void;
type CFRunLoopRef = *mut c_void;
type IOHIDManagerRef = *mut c_void;
type IOHIDDeviceRef = *mut c_void;
type IOReturn = i32;
type IOOptionBits = u32;
type IOHIDReportType = i32;
type CFIndex = isize;
type Boolean = u8;

const K_IO_OPTIONS_TYPE_NONE: IOOptionBits = 0;
const K_IOHID_REPORT_TYPE_OUTPUT: IOHIDReportType = 1;
const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_CF_NUMBER_SINT64_TYPE: i32 = 4;
const K_IORETURN_NOT_PERMITTED: u32 = 0xE000_02E2;

type IOHIDReportCallback = extern "C" fn(
    context: *mut c_void,
    result: IOReturn,
    sender: *mut c_void,
    report_type: IOHIDReportType,
    report_id: u32,
    report: *mut u8,
    report_length: CFIndex,
);

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFRunLoopDefaultMode: CFStringRef;
    fn CFRelease(cf: *const c_void);
    fn CFRetain(cf: *const c_void) -> *const c_void;
    fn CFGetTypeID(cf: *const c_void) -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFSetGetCount(set: CFSetRef) -> CFIndex;
    fn CFSetGetValues(set: CFSetRef, values: *mut *const c_void);
    fn CFNumberGetValue(number: *const c_void, value_type: i32, value_ptr: *mut c_void) -> Boolean;
    fn CFStringGetCStringPtr(string: CFStringRef, encoding: u32) -> *const c_char;
    fn CFStringGetCString(
        string: CFStringRef,
        buffer: *mut c_char,
        buffer_size: CFIndex,
        encoding: u32,
    ) -> Boolean;
    fn CFStringCreateWithCString(
        allocator: CFAllocatorRef,
        c_str: *const c_char,
        encoding: u32,
    ) -> CFStringRef;
    fn CFRunLoopGetCurrent() -> CFRunLoopRef;
    fn CFRunLoopRunInMode(
        mode: CFStringRef,
        seconds: f64,
        return_after_source_handled: Boolean,
    ) -> i32;
}

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOHIDManagerCreate(allocator: CFAllocatorRef, options: IOOptionBits) -> IOHIDManagerRef;
    fn IOHIDManagerSetDeviceMatching(manager: IOHIDManagerRef, matching: *const c_void);
    fn IOHIDManagerOpen(manager: IOHIDManagerRef, options: IOOptionBits) -> IOReturn;
    fn IOHIDManagerClose(manager: IOHIDManagerRef, options: IOOptionBits) -> IOReturn;
    fn IOHIDManagerCopyDevices(manager: IOHIDManagerRef) -> CFSetRef;
    fn IOHIDDeviceOpen(device: IOHIDDeviceRef, options: IOOptionBits) -> IOReturn;
    fn IOHIDDeviceClose(device: IOHIDDeviceRef, options: IOOptionBits) -> IOReturn;
    fn IOHIDDeviceGetProperty(device: IOHIDDeviceRef, key: CFStringRef) -> CFTypeRef;
    fn IOHIDDeviceSetReport(
        device: IOHIDDeviceRef,
        report_type: IOHIDReportType,
        report_id: CFIndex,
        report: *const u8,
        report_length: CFIndex,
    ) -> IOReturn;
    fn IOHIDDeviceRegisterInputReportCallback(
        device: IOHIDDeviceRef,
        report: *mut u8,
        report_length: CFIndex,
        callback: IOHIDReportCallback,
        context: *mut c_void,
    );
    fn IOHIDDeviceScheduleWithRunLoop(
        device: IOHIDDeviceRef,
        run_loop: CFRunLoopRef,
        run_loop_mode: CFStringRef,
    );
    fn IOHIDDeviceUnscheduleFromRunLoop(
        device: IOHIDDeviceRef,
        run_loop: CFRunLoopRef,
        run_loop_mode: CFStringRef,
    );
}

struct HidState {
    received: Vec<Vec<u8>>,
}

extern "C" fn input_report_callback(
    context: *mut c_void,
    _result: IOReturn,
    _sender: *mut c_void,
    _report_type: IOHIDReportType,
    _report_id: u32,
    report: *mut u8,
    report_length: CFIndex,
) {
    if context.is_null()
        || report.is_null()
        || _result != 0
        || report_length != REPORT_SIZE as CFIndex
    {
        return;
    }
    // The callback runs synchronously on our run loop while `IoHidTransport`
    // is borrowed exclusively by `request`, so &mut is sound here.
    let state = unsafe { &mut *(context as *mut HidState) };
    let bytes = unsafe { std::slice::from_raw_parts(report, report_length as usize) };
    state.received.push(bytes.to_vec());
    if state.received.len() > 16 {
        let excess = state.received.len() - 16;
        state.received.drain(0..excess);
    }
}

fn with_cf_string<T>(text: &str, f: impl FnOnce(CFStringRef) -> T) -> T {
    let c_string = CString::new(text).unwrap_or_else(|_| CString::new("").unwrap());
    let key = unsafe {
        CFStringCreateWithCString(
            std::ptr::null(),
            c_string.as_ptr(),
            K_CF_STRING_ENCODING_UTF8,
        )
    };
    let result = f(key);
    if !key.is_null() {
        unsafe { CFRelease(key) };
    }
    result
}

fn int_property(device: IOHIDDeviceRef, key: &str) -> Option<i64> {
    with_cf_string(key, |cf_key| {
        let value = unsafe { IOHIDDeviceGetProperty(device, cf_key) };
        if value.is_null() {
            return None;
        }
        let is_number = unsafe { CFGetTypeID(value) == CFNumberGetTypeID() };
        if !is_number {
            return None;
        }
        let mut number: i64 = 0;
        let ok = unsafe {
            CFNumberGetValue(
                value,
                K_CF_NUMBER_SINT64_TYPE,
                &mut number as *mut i64 as *mut c_void,
            )
        };
        if ok != 0 {
            Some(number)
        } else {
            None
        }
    })
}

fn string_property(device: IOHIDDeviceRef, key: &str) -> Option<String> {
    with_cf_string(key, |cf_key| {
        let value = unsafe { IOHIDDeviceGetProperty(device, cf_key) };
        if value.is_null() {
            return None;
        }
        let is_string = unsafe { CFGetTypeID(value) == CFStringGetTypeID() };
        if !is_string {
            return None;
        }
        let string = value as CFStringRef;
        let direct = unsafe { CFStringGetCStringPtr(string, K_CF_STRING_ENCODING_UTF8) };
        if !direct.is_null() {
            let text = unsafe { std::ffi::CStr::from_ptr(direct) };
            return Some(text.to_string_lossy().into_owned());
        }
        let mut buffer = [0u8; 256];
        let ok = unsafe {
            CFStringGetCString(
                string,
                buffer.as_mut_ptr() as *mut c_char,
                buffer.len() as CFIndex,
                K_CF_STRING_ENCODING_UTF8,
            )
        };
        if ok != 0 {
            let len = buffer.iter().position(|&b| b == 0).unwrap_or(buffer.len());
            Some(String::from_utf8_lossy(&buffer[..len]).into_owned())
        } else {
            None
        }
    })
}

/// Build a `VIADevice` description for a Raw HID 0xFF60/0x61 interface.
fn describe(device: IOHIDDeviceRef) -> Option<VIADevice> {
    let usage_page = int_property(device, "PrimaryUsagePage")?;
    let usage = int_property(device, "PrimaryUsage")?;
    if usage_page != VIA_RAW_USAGE_PAGE as i64 || usage != VIA_RAW_USAGE as i64 {
        return None;
    }
    let product = string_property(device, "Product").unwrap_or_else(|| "VIA Keyboard".to_string());
    let transport = string_property(device, "Transport").unwrap_or_default();
    Some(VIADevice {
        product,
        vendor_id: int_property(device, "VendorID").unwrap_or(0) as u16,
        product_id: int_property(device, "ProductID").unwrap_or(0) as u16,
        location_id: int_property(device, "LocationID").unwrap_or(0) as u32,
        transport,
    })
}

struct DeviceList {
    manager: IOHIDManagerRef,
    devices: Vec<(IOHIDDeviceRef, VIADevice)>,
}

impl DeviceList {
    fn open() -> Result<Self, DeviceError> {
        let manager = unsafe { IOHIDManagerCreate(std::ptr::null(), K_IO_OPTIONS_TYPE_NONE) };
        if manager.is_null() {
            return Err(DeviceError::OpenFailed(-1));
        }
        unsafe { IOHIDManagerSetDeviceMatching(manager, std::ptr::null()) };
        // Matching all devices can fail for protected keyboard interfaces while
        // the vendor Raw HID collection remains usable; device open is the real
        // permission check.
        let _ = unsafe { IOHIDManagerOpen(manager, K_IO_OPTIONS_TYPE_NONE) };
        let set = unsafe { IOHIDManagerCopyDevices(manager) };
        let mut described = Vec::new();
        if !set.is_null() {
            let count = unsafe { CFSetGetCount(set) };
            if count > 0 {
                let mut raw_devices = vec![std::ptr::null::<c_void>(); count as usize];
                unsafe { CFSetGetValues(set, raw_devices.as_mut_ptr()) };
                for raw in raw_devices {
                    if raw.is_null() {
                        continue;
                    }
                    let device = raw as IOHIDDeviceRef;
                    if let Some(info) = describe(device) {
                        // Retain each device independently of the set lifetime.
                        unsafe { CFRetain(device as *const c_void) };
                        described.push((device, info));
                    }
                }
            }
            unsafe { CFRelease(set) };
        }
        described.sort_by(|lhs, rhs| {
            let a = &lhs.1;
            let b = &rhs.1;
            (a.vendor_id, a.product_id, a.location_id, a.id()).cmp(&(
                b.vendor_id,
                b.product_id,
                b.location_id,
                b.id(),
            ))
        });
        Ok(Self {
            manager,
            devices: described,
        })
    }

    /// Remove and return the retained `IOHIDDeviceRef` matching `wanted`.
    /// Ownership of the retained reference moves to the caller.
    fn take_device(&mut self, wanted: &VIADevice) -> Option<IOHIDDeviceRef> {
        let position = self
            .devices
            .iter()
            .position(|(_, info)| info.same_physical_device(wanted))?;
        Some(self.devices.remove(position).0)
    }

    fn close_manager(&mut self) {
        if !self.manager.is_null() {
            unsafe {
                IOHIDManagerClose(self.manager, K_IO_OPTIONS_TYPE_NONE);
                CFRelease(self.manager);
            }
            self.manager = std::ptr::null_mut();
        }
    }
}

impl Drop for DeviceList {
    fn drop(&mut self) {
        for (device, _) in &self.devices {
            if !device.is_null() {
                unsafe { CFRelease(*device as *const c_void) };
            }
        }
        self.devices.clear();
        self.close_manager();
    }
}

pub fn discover() -> Result<Vec<VIADevice>, DeviceError> {
    let list = DeviceList::open()?;
    let devices = list.devices.iter().map(|(_, info)| info.clone()).collect();
    Ok(devices)
}

/// Non-exclusive IOHID Raw HID connection. Must be used from one thread.
pub struct IoHidTransport {
    manager: IOHIDManagerRef,
    device: IOHIDDeviceRef,
    run_loop: CFRunLoopRef,
    _input_buffer: Box<[u8; 64]>,
    state: Box<HidState>,
    timeout: Duration,
    closed: bool,
}

impl IoHidTransport {
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn set_timeout(&mut self, timeout: Duration) {
        self.timeout = timeout;
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        if !self.device.is_null() {
            unsafe {
                IOHIDDeviceUnscheduleFromRunLoop(self.device, self.run_loop, kCFRunLoopDefaultMode);
                IOHIDDeviceClose(self.device, K_IO_OPTIONS_TYPE_NONE);
                CFRelease(self.device);
            }
            self.device = std::ptr::null_mut();
        }
        if !self.manager.is_null() {
            unsafe {
                IOHIDManagerClose(self.manager, K_IO_OPTIONS_TYPE_NONE);
                CFRelease(self.manager);
            }
            self.manager = std::ptr::null_mut();
        }
    }

    fn pump(seconds: f64, return_after_source: bool) {
        unsafe {
            CFRunLoopRunInMode(
                kCFRunLoopDefaultMode,
                seconds,
                u8::from(return_after_source),
            );
        }
    }

    fn drain(&mut self) {
        self.state.received.clear();
        Self::pump(0.002, true);
        self.state.received.clear();
    }
}

impl Transport for IoHidTransport {
    fn request(&mut self, report: &[u8; REPORT_SIZE]) -> Result<Vec<u8>, DeviceError> {
        if self.closed || self.device.is_null() {
            return Err(DeviceError::NotConnected);
        }
        self.drain();
        let status = unsafe {
            IOHIDDeviceSetReport(
                self.device,
                K_IOHID_REPORT_TYPE_OUTPUT,
                0,
                report.as_ptr(),
                REPORT_SIZE as CFIndex,
            )
        };
        if status != 0 {
            return Err(DeviceError::OpenFailed(status));
        }
        let command = report[0];
        let deadline = Instant::now() + self.timeout;
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = deadline.duration_since(now).as_secs_f64();
            Self::pump(remaining.min(0.01), true);
            if let Some(found) = self
                .state
                .received
                .iter()
                .find(|candidate| candidate.len() >= 2 && candidate[0] == command)
            {
                return Ok(found.clone());
            }
        }
        Err(DeviceError::Timeout { command })
    }
}

impl Drop for IoHidTransport {
    fn drop(&mut self) {
        self.close();
    }
}

pub fn open(wanted: &VIADevice) -> Result<IoHidTransport, DeviceError> {
    let mut list = DeviceList::open()?;
    // `take_device` transfers the retained device reference out of the list so
    // there is exactly one owner until `IoHidTransport` takes over.
    let device = match list.take_device(wanted) {
        Some(device) => device,
        None => return Err(DeviceError::DeviceNotFound),
    };

    // Keep the manager alive for the lifetime of the connection. Null it out in
    // the list so DeviceList::drop releases only its remaining device refs and
    // never closes the manager behind the transport's back.
    let manager = list.manager;
    list.manager = std::ptr::null_mut();
    // kIO_OPTIONS_TYPE_NONE is non-exclusive: ordinary keyboard typing keeps
    // working while the VIA vendor collection is open.
    let status = unsafe { IOHIDDeviceOpen(device, K_IO_OPTIONS_TYPE_NONE) };
    if status != 0 {
        unsafe {
            CFRelease(device as *const c_void);
            IOHIDManagerClose(manager, K_IO_OPTIONS_TYPE_NONE);
            CFRelease(manager);
        }
        return if status as u32 == K_IORETURN_NOT_PERMITTED {
            Err(DeviceError::PermissionDenied)
        } else {
            Err(DeviceError::OpenFailed(status))
        };
    }

    let run_loop = unsafe { CFRunLoopGetCurrent() };
    if run_loop.is_null() {
        unsafe {
            IOHIDDeviceClose(device, K_IO_OPTIONS_TYPE_NONE);
            CFRelease(device as *const c_void);
            IOHIDManagerClose(manager, K_IO_OPTIONS_TYPE_NONE);
            CFRelease(manager);
        }
        return Err(DeviceError::OpenFailed(-1));
    }

    let mut input_buffer = Box::new([0u8; 64]);
    let mut state = Box::new(HidState {
        received: Vec::new(),
    });
    let context = (&mut *state) as *mut HidState as *mut c_void;
    unsafe {
        IOHIDDeviceRegisterInputReportCallback(
            device,
            input_buffer.as_mut_ptr(),
            input_buffer.len() as CFIndex,
            input_report_callback,
            context,
        );
        IOHIDDeviceScheduleWithRunLoop(device, run_loop, kCFRunLoopDefaultMode);
    }

    Ok(IoHidTransport {
        manager,
        device,
        run_loop,
        _input_buffer: input_buffer,
        state,
        timeout: Duration::from_millis(400),
        closed: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_report() -> [u8; REPORT_SIZE] {
        let mut report = [0u8; REPORT_SIZE];
        report[0] = 0x12;
        report[31] = 0xAB;
        report
    }

    #[test]
    fn input_report_callback_keeps_only_valid_reports() {
        let mut state = Box::new(HidState {
            received: Vec::new(),
        });
        let context = (&mut *state) as *mut HidState as *mut c_void;
        let report = valid_report();

        input_report_callback(
            context,
            0,
            std::ptr::null_mut(),
            K_IOHID_REPORT_TYPE_OUTPUT,
            0,
            report.as_ptr() as *mut u8,
            REPORT_SIZE as CFIndex,
        );
        // Unsuccessful result, short length, null report or null context are ignored.
        input_report_callback(
            context,
            -1,
            std::ptr::null_mut(),
            K_IOHID_REPORT_TYPE_OUTPUT,
            0,
            report.as_ptr() as *mut u8,
            REPORT_SIZE as CFIndex,
        );
        input_report_callback(
            context,
            0,
            std::ptr::null_mut(),
            K_IOHID_REPORT_TYPE_OUTPUT,
            0,
            report.as_ptr() as *mut u8,
            (REPORT_SIZE - 1) as CFIndex,
        );
        input_report_callback(
            context,
            0,
            std::ptr::null_mut(),
            K_IOHID_REPORT_TYPE_OUTPUT,
            0,
            std::ptr::null_mut(),
            REPORT_SIZE as CFIndex,
        );
        input_report_callback(
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            K_IOHID_REPORT_TYPE_OUTPUT,
            0,
            report.as_ptr() as *mut u8,
            REPORT_SIZE as CFIndex,
        );

        assert_eq!(state.received, vec![report.to_vec()]);
    }

    #[test]
    fn input_report_callback_caps_buffered_reports_at_16() {
        let mut state = Box::new(HidState {
            received: Vec::new(),
        });
        let context = (&mut *state) as *mut HidState as *mut c_void;
        for sequence in 0..24u8 {
            let mut report = [0u8; REPORT_SIZE];
            report[0] = sequence;
            input_report_callback(
                context,
                0,
                std::ptr::null_mut(),
                K_IOHID_REPORT_TYPE_OUTPUT,
                0,
                report.as_ptr() as *mut u8,
                REPORT_SIZE as CFIndex,
            );
        }
        assert_eq!(state.received.len(), 16);
        assert_eq!(state.received.first().map(|r| r[0]), Some(8));
        assert_eq!(state.received.last().map(|r| r[0]), Some(23));
    }
}
