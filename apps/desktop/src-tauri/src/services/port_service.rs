use crate::error::{AppError, AppResult};
use std::net::TcpListener;

pub fn is_listening(port: u16) -> AppResult<bool> {
    for host in ["127.0.0.1", "::1"] {
        match TcpListener::bind((host, port)) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => return Ok(true),
            Err(error)
                if host == "::1"
                    && (error.kind() == std::io::ErrorKind::AddrNotAvailable
                        || matches!(error.raw_os_error(), Some(10047 | 97 | 47))) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(false)
}

pub fn ensure_available(port: u16) -> AppResult<()> {
    if is_listening(port)? {
        return Err(AppError::PortInUse(port));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn detects_ipv6_localhost_before_start() {
        let Ok(listener) = TcpListener::bind(("::1", 0)) else {
            return;
        };
        let port = listener.local_addr().unwrap().port();
        assert!(matches!(
            ensure_available(port),
            Err(AppError::PortInUse(_))
        ));
    }

    #[test]
    fn detects_a_bound_port() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind test port");
        let port = listener.local_addr().expect("read test port").port();
        assert!(is_listening(port).expect("check test port"));
    }
}
