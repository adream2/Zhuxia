//! CNG 探针：确认本机 bcrypt 的 PBKDF2 / AES-GCM 调用序列（导出包依赖它）。
//!
//! 用法：cargo run --example cng_probe -p clipboard

use windows::Win32::Security::Cryptography::*;

fn main() {
    unsafe {
        let mut alg = BCRYPT_ALG_HANDLE::default();
        let st = BCryptOpenAlgorithmProvider(
            &mut alg, BCRYPT_SHA256_ALGORITHM, None, BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0));
        println!("OpenAlgorithmProvider(SHA256) status=0x{:08X} handle={:?}", st.0, alg.0);

        let mut key = [0u8; 32];
        let st = BCryptDeriveKeyPBKDF2(alg, Some(b"pass"), Some(&[7u8; 16]), 1000, &mut key, 0);
        println!("PBKDF2 status=0x{:08X} key[0..4]={:?}", st.0, &key[..4]);

        // 用同一个句柄问个属性：能通说明句柄本身没问题，问题在 PBKDF2 的调用方式
        let mut buf = [0u8; 4];
        let mut got = 0u32;
        let st = BCryptGetProperty(
            BCRYPT_HANDLE(alg.0), BCRYPT_OBJECT_LENGTH, Some(&mut buf), &mut got, 0);
        println!("GetProperty(OBJECT_LENGTH) status=0x{:08X} got={got} val={:?}", st.0, buf);

        // 换个写法：用 BCRYPT_PBKDF2_ALGORITHM 打开
        let mut alg2 = BCRYPT_ALG_HANDLE::default();
        let st = BCryptOpenAlgorithmProvider(
            &mut alg2, BCRYPT_PBKDF2_ALGORITHM, None, BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0));
        println!("OpenAlgorithmProvider(PBKDF2) status=0x{:08X} handle={:?}", st.0, alg2.0);
        let mut key2 = [0u8; 32];
        let st = BCryptDeriveKeyPBKDF2(alg2, Some(b"pass"), Some(&[7u8; 16]), 1000, &mut key2, 0);
        println!("PBKDF2(alg2) status=0x{:08X} same={}", st.0, key == key2);

        let _ = BCryptCloseAlgorithmProvider(alg, 0);
        let _ = BCryptCloseAlgorithmProvider(alg2, 0);

        // 第三种：带 HMAC 标志打开 PRF（部分实现要求句柄以 HMAC 方式打开）
        let mut alg3 = BCRYPT_ALG_HANDLE::default();
        let st = BCryptOpenAlgorithmProvider(
            &mut alg3, BCRYPT_SHA256_ALGORITHM, None, BCRYPT_ALG_HANDLE_HMAC_FLAG);
        println!("OpenAlgorithmProvider(SHA256, HMAC) status=0x{:08X}", st.0);
        let mut key3 = [0u8; 32];
        let st = BCryptDeriveKeyPBKDF2(alg3, Some(b"pass"), Some(&[7u8; 16]), 1000, &mut key3, 0);
        println!("PBKDF2(HMAC 句柄) status=0x{:08X} key[0..4]={:?}", st.0, &key3[..4]);
        let _ = BCryptCloseAlgorithmProvider(alg3, 0);
    }
}
