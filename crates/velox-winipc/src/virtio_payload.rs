//! Формат private escape VirtIO GPU: четыре 16-битных поля.
//! ABI: https://github.com/virtio-win/kvm-guest-drivers-windows/blob/master/viogpu/shared/viogpum.h

/// GET_CUSTOM_RESOLUTION / SET_CUSTOM_RESOLUTION с четырьмя байтами данных.
pub(super) fn resolution_payload(set: bool, size: (u16, u16)) -> [u16; 4] {
    [if set { 2 } else { 1 }, 4, size.0, size.1]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_resolution_escape_layout() {
        let data = resolution_payload(true, (1200, 700));
        assert_eq!(std::mem::size_of_val(&data), 8);
        assert_eq!(data, [2, 4, 1200, 700]);
        assert_eq!(resolution_payload(false, (0, 0)), [1, 4, 0, 0]);
    }
}
