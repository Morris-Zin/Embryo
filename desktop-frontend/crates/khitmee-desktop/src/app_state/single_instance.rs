use std::io;

pub const INSTANCE_PIPE_NAME: &str = r"\\.\pipe\KhitmeeDesktop.SingleInstance";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchArgs {
    pub route: Option<String>,
}

pub fn parse_launch_args(args: impl IntoIterator<Item = String>) -> Result<LaunchArgs, String> {
    let mut route = None;
    for arg in args {
        if arg.starts_with('-') {
            return Err(format!("unsupported launch option: {arg}"));
        }
        if route.is_some() {
            return Err("only one route argument is supported".to_owned());
        }
        route = Some(parse_route_argument(&arg)?);
    }
    Ok(LaunchArgs { route })
}

pub fn parse_route_argument(raw: &str) -> Result<String, String> {
    let route = raw.trim();
    if route != "/app" && !route.starts_with("/app/") {
        return Err("route must be a Frappe Desk path beginning with /app".to_owned());
    }
    if route.chars().any(char::is_whitespace) || route.contains('#') {
        return Err("route contains unsupported whitespace or fragment syntax".to_owned());
    }
    Ok(route.to_owned())
}

pub enum InstanceAcquisition {
    Primary(PrimaryInstance),
    Secondary,
}

pub struct PrimaryInstance {
    #[cfg(windows)]
    pipe_name: String,
    #[cfg(windows)]
    first_pipe: windows_imp::OwnedHandle,
    #[cfg(not(windows))]
    _private: (),
}

pub fn acquire_single_instance(route: Option<&str>) -> io::Result<InstanceAcquisition> {
    #[cfg(windows)]
    {
        match windows_imp::try_create_first_pipe(INSTANCE_PIPE_NAME)? {
            Some(_first_pipe) => {
                return Ok(InstanceAcquisition::Primary(PrimaryInstance {
                    pipe_name: INSTANCE_PIPE_NAME.to_owned(),
                    first_pipe: _first_pipe,
                }));
            }
            None => {
                windows_imp::forward_to_existing(INSTANCE_PIPE_NAME, route.unwrap_or(""))?;
                return Ok(InstanceAcquisition::Secondary);
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = route;
        Ok(InstanceAcquisition::Primary(PrimaryInstance { _private: () }))
    }
}

impl PrimaryInstance {
    pub fn start_listener(self, on_route: impl Fn(Option<String>) + Send + 'static) {
        #[cfg(windows)]
        windows_imp::spawn_listener(self.pipe_name, self.first_pipe, on_route);
        #[cfg(not(windows))]
        let _ = on_route;
    }
}

#[cfg(windows)]
mod windows_imp {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;
    use std::thread;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND,
        ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE,
        INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FlushFileBuffers, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE,
        OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, WaitNamedPipeW,
        PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };

    pub(super) struct OwnedHandle(HANDLE);

    // Ownership of the pipe handle is transferred to the listener thread and closed exactly once.
    unsafe impl Send for OwnedHandle {}

    impl OwnedHandle {
        fn raw(&self) -> HANDLE {
            self.0
        }
    }

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    fn wide(value: &str) -> Vec<u16> {
        OsStr::new(value)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn last_error() -> io::Error {
        io::Error::last_os_error()
    }

    fn create_pipe(pipe_name: &str, first_instance: bool) -> io::Result<OwnedHandle> {
        let open_mode = if first_instance {
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            PIPE_ACCESS_DUPLEX
        };
        let handle = unsafe {
            CreateNamedPipeW(
                wide(pipe_name).as_ptr(),
                open_mode,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                PIPE_UNLIMITED_INSTANCES,
                4096,
                4096,
                0,
                ptr::null(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            Err(last_error())
        } else {
            Ok(OwnedHandle(handle))
        }
    }

    pub fn try_create_first_pipe(pipe_name: &str) -> io::Result<Option<OwnedHandle>> {
        match create_pipe(pipe_name, true) {
            Ok(pipe) => Ok(Some(pipe)),
            Err(err) if err.raw_os_error() == Some(ERROR_ALREADY_EXISTS as i32) => Ok(None),
            Err(err) => Err(err),
        }
    }

    pub fn forward_to_existing(pipe_name: &str, route: &str) -> io::Result<()> {
        let pipe_name_wide = wide(pipe_name);
        let client = loop {
            let handle = unsafe {
                CreateFileW(
                    pipe_name_wide.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    ptr::null(),
                    OPEN_EXISTING,
                    0,
                    ptr::null_mut(),
                )
            };
            if handle != INVALID_HANDLE_VALUE {
                break OwnedHandle(handle);
            }
            let error = unsafe { GetLastError() };
            if error == ERROR_PIPE_BUSY {
                if unsafe { WaitNamedPipeW(pipe_name_wide.as_ptr(), 3000) } == 0 {
                    return Err(last_error());
                }
                continue;
            }
            if error == ERROR_FILE_NOT_FOUND {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "existing Khitmee instance pipe was not found",
                ));
            }
            return Err(last_error());
        };
        write_all(client.raw(), route.as_bytes())
    }

    fn write_all(handle: HANDLE, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            let mut written = 0u32;
            let ok = unsafe {
                WriteFile(
                    handle,
                    bytes.as_ptr(),
                    bytes.len() as u32,
                    &mut written,
                    ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(last_error());
            }
            bytes = &bytes[written as usize..];
        }
        Ok(())
    }

    fn read_message(server: &OwnedHandle) -> io::Result<Option<String>> {
        let connected = unsafe { ConnectNamedPipe(server.raw(), ptr::null_mut()) };
        if connected == 0 && unsafe { GetLastError() } != ERROR_PIPE_CONNECTED {
            return Err(last_error());
        }
        let mut buffer = [0u8; 4096];
        let mut read = 0u32;
        let ok = unsafe {
            ReadFile(
                server.raw(),
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                &mut read,
                ptr::null_mut(),
            )
        };
        unsafe {
            FlushFileBuffers(server.raw());
            DisconnectNamedPipe(server.raw());
        }
        if ok == 0 {
            return Err(last_error());
        }
        let payload = String::from_utf8_lossy(&buffer[..read as usize]).trim().to_owned();
        if payload.is_empty() {
            Ok(None)
        } else {
            Ok(Some(payload))
        }
    }

    pub fn spawn_listener(
        pipe_name: String,
        first_pipe: OwnedHandle,
        on_route: impl Fn(Option<String>) + Send + 'static,
    ) {
        thread::spawn(move || {
            let mut server = first_pipe;
            loop {
                match read_message(&server) {
                    Ok(route) => on_route(route),
                    Err(_) => {
                        server = match create_pipe(&pipe_name, false) {
                            Ok(server) => server,
                            Err(_) => return,
                        };
                        continue;
                    }
                }
                server = match create_pipe(&pipe_name, false) {
                    Ok(server) => server,
                    Err(_) => return,
                };
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_args_mean_no_forwarded_route() {
        assert_eq!(parse_launch_args(Vec::<String>::new()).unwrap(), LaunchArgs::default());
    }

    #[test]
    fn parses_desk_route_argument() {
        let parsed = parse_launch_args(vec!["/app/sales-invoice/ACC-SINV-0001".to_owned()]).unwrap();
        assert_eq!(parsed.route.as_deref(), Some("/app/sales-invoice/ACC-SINV-0001"));
    }

    #[test]
    fn rejects_non_desk_routes() {
        assert!(parse_launch_args(vec!["sales-invoice".to_owned()]).is_err());
        assert!(parse_launch_args(vec!["https://example.test/app".to_owned()]).is_err());
    }

    #[test]
    fn rejects_multiple_routes_and_options() {
        assert!(parse_launch_args(vec!["/app".to_owned(), "/app/home".to_owned()]).is_err());
        assert!(parse_launch_args(vec!["--inspect".to_owned()]).is_err());
    }

    #[test]
    fn accepts_root_desk_route() {
        assert_eq!(parse_route_argument("/app").unwrap(), "/app");
    }
}
