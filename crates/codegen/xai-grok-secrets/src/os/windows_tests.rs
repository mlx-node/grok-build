use ::windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_NO_SUCH_LOGON_SESSION, ERROR_NOT_FOUND, ERROR_TIMEOUT,
};

use super::{code, credman};

#[test]
fn the_plain_codes_are_the_win32_codes() {
    for (plain, win32) in [
        (credman::ERROR_ACCESS_DENIED, ERROR_ACCESS_DENIED),
        (credman::ERROR_NOT_FOUND, ERROR_NOT_FOUND),
        (
            credman::ERROR_NO_SUCH_LOGON_SESSION,
            ERROR_NO_SUCH_LOGON_SESSION,
        ),
        (credman::ERROR_TIMEOUT, ERROR_TIMEOUT),
    ] {
        assert_eq!(plain, win32.0);
        let error = ::windows::core::Error::from(win32.to_hresult());
        assert_eq!(code(&error), Some(plain), "{error}");
    }
}
