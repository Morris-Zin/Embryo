use std::io;
use std::path::Path;

pub const INSTANCE_PIPE_NAME: &str = r"\\.\pipe\KhitmeeDesktop.SingleInstance";
const MAX_MESSAGE: usize = 4096;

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
    let path = route
        .split('?')
        .next()
        .unwrap_or_default()
        .trim_end_matches('/');
    let counter_alias = matches!(path, "/khitmee_sales" | "/khitmee_transfer");
    if route != "/app" && !route.starts_with("/app/") && !counter_alias {
        return Err("route must be a Frappe Desk path beginning with /app".to_owned());
    }
    if route.len() > MAX_MESSAGE
        || route
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
        || route.contains('#')
    {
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
    first_pipe: windows_imp::OwnedHandle,
    #[cfg(not(windows))]
    _private: (),
}

pub fn acquire_single_instance(
    state_path: &Path,
    route: Option<&str>,
) -> io::Result<InstanceAcquisition> {
    #[cfg(windows)]
    {
        let pipe_name = windows_imp::session_pipe_name(state_path)?;
        match windows_imp::try_create_first_pipe(&pipe_name)? {
            Some(first_pipe) => {
                return Ok(InstanceAcquisition::Primary(PrimaryInstance { first_pipe }));
            }
            None => {
                windows_imp::forward_to_existing(&pipe_name, route)?;
                return Ok(InstanceAcquisition::Secondary);
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (state_path, route);
        Ok(InstanceAcquisition::Primary(PrimaryInstance {
            _private: (),
        }))
    }
}

impl PrimaryInstance {
    pub fn start_listener(self, on_route: impl Fn(Option<String>) + Send + 'static) {
        #[cfg(windows)]
        windows_imp::spawn_listener(self.first_pipe, on_route);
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
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_BUSY,
        ERROR_PIPE_CONNECTED, GENERIC_READ, HANDLE, INVALID_HANDLE_VALUE, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED,
        FILE_WRITE_DATA, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeServerProcessId,
        WaitNamedPipeW, PIPE_READMODE_MESSAGE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE,
        PIPE_WAIT,
    };
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE};
    use windows_sys::Win32::System::IO::{
        CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;

    const CONNECT_WAIT_MS: u32 = 3000;
    // A secondary waiting for the pipe can outlast a stalled connected client.
    const SERVER_EXCHANGE_TIMEOUT: Duration = Duration::from_secs(2);
    const CLIENT_EXCHANGE_TIMEOUT: Duration = Duration::from_secs(3);

    pub(super) struct OwnedHandle(HANDLE);

    // Ownership of the pipe handle is transferred to the listener thread and closed exactly once.
    unsafe impl Send for OwnedHandle {}

    impl OwnedHandle {
        fn raw(&self) -> HANDLE {
            self.0
        }

        fn read(&self, buffer: &mut [u8], deadline: Instant) -> io::Result<usize> {
            self.overlapped(Some(deadline), |operation| unsafe {
                ReadFile(
                    self.raw(),
                    buffer.as_mut_ptr(),
                    buffer.len() as u32,
                    ptr::null_mut(),
                    operation,
                )
            })
        }

        fn write(&self, buffer: &[u8], deadline: Instant) -> io::Result<()> {
            let written = self.overlapped(Some(deadline), |operation| unsafe {
                WriteFile(
                    self.raw(),
                    buffer.as_ptr(),
                    buffer.len() as u32,
                    ptr::null_mut(),
                    operation,
                )
            })?;
            if written != buffer.len() {
                return Err(io::ErrorKind::WriteZero.into());
            }
            Ok(())
        }

        fn overlapped(
            &self,
            deadline: Option<Instant>,
            start: impl FnOnce(*mut OVERLAPPED) -> i32,
        ) -> io::Result<usize> {
            let event = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
            if event.is_null() {
                return Err(last_error());
            }
            let event = OwnedHandle(event);
            let mut operation = OVERLAPPED {
                hEvent: event.raw(),
                ..Default::default()
            };
            if start(&mut operation) == 0 {
                let error = last_error();
                if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                    return Err(error);
                }
            }
            let wait_ms = deadline.map_or(INFINITE, |deadline| {
                deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis()
                    .max(1) as u32
            });
            let mut count = 0;
            if unsafe { GetOverlappedResultEx(self.raw(), &mut operation, &mut count, wait_ms, 0) }
                != 0
            {
                return Ok(count as usize);
            }
            let error = last_error();
            if error.raw_os_error() == Some(WAIT_TIMEOUT as i32) {
                // Cancellation is asynchronous. The buffer and OVERLAPPED must stay valid
                // until Windows completes the canceled operation.
                unsafe {
                    CancelIoEx(self.raw(), &operation);
                    GetOverlappedResult(self.raw(), &operation, &mut count, 1);
                }
                return Err(io::ErrorKind::TimedOut.into());
            }
            Err(error)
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

    pub fn session_pipe_name(state_path: &Path) -> io::Result<String> {
        let mut session = 0;
        if unsafe { ProcessIdToSessionId(std::process::id(), &mut session) } == 0 {
            return Err(last_error());
        }
        Ok(format!(
            "{INSTANCE_PIPE_NAME}.{session}.{}",
            super::super::local_state::profile_id(state_path)
        ))
    }

    pub fn try_create_first_pipe(pipe_name: &str) -> io::Result<Option<OwnedHandle>> {
        let handle = unsafe {
            CreateNamedPipeW(
                wide(pipe_name).as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                1,
                MAX_MESSAGE as u32,
                CONNECT_WAIT_MS,
                ptr::null(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            let error = last_error();
            if error.raw_os_error().is_some_and(|code| {
                code == ERROR_ACCESS_DENIED as i32 || code == ERROR_PIPE_BUSY as i32
            }) {
                Ok(None)
            } else {
                Err(error)
            }
        } else {
            Ok(Some(OwnedHandle(handle)))
        }
    }

    fn open_client(pipe_name: &[u16]) -> io::Result<OwnedHandle> {
        let handle = unsafe {
            CreateFileW(
                pipe_name.as_ptr(),
                GENERIC_READ | FILE_WRITE_DATA,
                0,
                ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            Err(last_error())
        } else {
            Ok(OwnedHandle(handle))
        }
    }

    fn connect_client(pipe_name: &str) -> io::Result<OwnedHandle> {
        let pipe_name_wide = wide(pipe_name);
        let connect_deadline = Instant::now() + Duration::from_millis(u64::from(CONNECT_WAIT_MS));
        loop {
            match open_client(&pipe_name_wide) {
                Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                    let remaining = connect_deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(error);
                    }
                    let wait_ms = u32::try_from(remaining.as_millis())
                        .unwrap_or(CONNECT_WAIT_MS)
                        .max(1);
                    if unsafe { WaitNamedPipeW(pipe_name_wide.as_ptr(), wait_ms) } == 0 {
                        return Err(last_error());
                    }
                }
                result => return result,
            }
        }
    }

    pub fn forward_to_existing(pipe_name: &str, route: Option<&str>) -> io::Result<()> {
        let client = connect_client(pipe_name)?;
        let bytes = route.unwrap_or("\n").as_bytes();
        let mut primary_pid = 0;
        unsafe {
            if GetNamedPipeServerProcessId(client.raw(), &mut primary_pid) != 0 {
                AllowSetForegroundWindow(primary_pid);
            }
        }
        let deadline = Instant::now() + CLIENT_EXCHANGE_TIMEOUT;
        client.write(bytes, deadline)?;
        let mut ack = [0];
        if client.read(&mut ack, deadline)? != 1 || ack != [1] {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }

    fn read_message(server: &OwnedHandle) -> io::Result<Option<String>> {
        let connection = server.overlapped(None, |operation| unsafe {
            ConnectNamedPipe(server.raw(), operation)
        });
        if let Err(error) = connection {
            match error.raw_os_error().map(|code| code as u32) {
                Some(ERROR_PIPE_CONNECTED) => {}
                Some(ERROR_NO_DATA) => {
                    unsafe { DisconnectNamedPipe(server.raw()) };
                    return Err(error);
                }
                _ => return Err(error),
            }
        }
        let deadline = Instant::now() + SERVER_EXCHANGE_TIMEOUT;
        let mut buffer = [0; MAX_MESSAGE];
        let message = server.read(&mut buffer, deadline).and_then(|read| {
            let message = parse_message(&buffer[..read]);
            if server.write(&[u8::from(message.is_ok())], deadline).is_ok() {
                // Disconnect would discard an unread ack. The client closes after reading
                // it, so wait for that close with the same deadline as the route and ack.
                let _ = server.read(&mut [0], deadline);
            }
            message
        });
        unsafe { DisconnectNamedPipe(server.raw()) };
        message
    }

    fn parse_message(bytes: &[u8]) -> io::Result<Option<String>> {
        let payload = std::str::from_utf8(bytes).map_err(|_| io::ErrorKind::InvalidData)?;
        if payload == "\n" {
            return Ok(None);
        }
        parse_route_argument(payload)
            .map(Some)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
    }

    pub fn spawn_listener(
        first_pipe: OwnedHandle,
        on_route: impl Fn(Option<String>) + Send + 'static,
    ) {
        thread::spawn(move || loop {
            if let Ok(route) = read_message(&first_pipe) {
                on_route(route);
            }
        });
    }

    #[cfg(test)]
    #[test]
    fn listener_recovers_when_connected_clients_stall() {
        let name = format!("{INSTANCE_PIPE_NAME}.stall-test.{}", std::process::id());
        let server = try_create_first_pipe(&name).unwrap().unwrap();
        let path = "/app/sales-invoice";
        let (send, receive) = std::sync::mpsc::channel();
        spawn_listener(server, move |route| send.send(route).unwrap());

        let stalled_before_route = connect_client(&name).unwrap();
        forward_to_existing(&name, Some(path)).unwrap();
        assert_eq!(
            receive
                .recv_timeout(CLIENT_EXCHANGE_TIMEOUT)
                .unwrap()
                .as_deref(),
            Some(path)
        );
        drop(stalled_before_route);

        let stalled_before_ack = connect_client(&name).unwrap();
        stalled_before_ack
            .write(b"\n", Instant::now() + CLIENT_EXCHANGE_TIMEOUT)
            .unwrap();
        forward_to_existing(&name, Some(path)).unwrap();
        assert_eq!(receive.recv_timeout(CLIENT_EXCHANGE_TIMEOUT).unwrap(), None);
        assert_eq!(
            receive
                .recv_timeout(CLIENT_EXCHANGE_TIMEOUT)
                .unwrap()
                .as_deref(),
            Some(path)
        );
        drop(stalled_before_ack);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_args_mean_no_forwarded_route() {
        assert_eq!(
            parse_launch_args(Vec::<String>::new()).unwrap(),
            LaunchArgs::default()
        );
    }

    #[test]
    fn parses_desk_route_argument() {
        let parsed =
            parse_launch_args(vec!["/app/sales-invoice/ACC-SINV-0001".to_owned()]).unwrap();
        assert_eq!(
            parsed.route.as_deref(),
            Some("/app/sales-invoice/ACC-SINV-0001")
        );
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

    #[cfg(windows)]
    #[test]
    fn one_windows_listener_receives_focus_and_route_requests() {
        use std::sync::mpsc;
        use std::time::Duration;

        let name = format!("{INSTANCE_PIPE_NAME}.test.{}", std::process::id());
        let server = windows_imp::try_create_first_pipe(&name).unwrap().unwrap();
        assert!(windows_imp::try_create_first_pipe(&name).unwrap().is_none());

        let (send, receive) = mpsc::channel();
        windows_imp::spawn_listener(server, move |route| {
            let _ = send.send(route);
        });
        windows_imp::forward_to_existing(&name, None).unwrap();
        assert_eq!(receive.recv_timeout(Duration::from_secs(3)).unwrap(), None);
        let path = "/app/sales-invoice/ACC-SINV-0001";
        windows_imp::forward_to_existing(&name, Some(path)).unwrap();
        assert_eq!(
            receive
                .recv_timeout(Duration::from_secs(3))
                .unwrap()
                .as_deref(),
            Some(path)
        );
    }
}
