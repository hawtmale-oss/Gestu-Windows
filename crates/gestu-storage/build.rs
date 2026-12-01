fn main() {
    let src_dir = sqlcipher_src::source_dir();
    let ltc_include = src_dir.join(sqlcipher_src::LIBTOMCRYPT_INCLUDE_DIR);

    let ltc_flags = [
        "-DLTC_SOURCE",
        "-DLTC_NOTHING",
        "-DLTC_RIJNDAEL",
        "-DLTC_CBC_MODE",
        "-DLTC_SHA1",
        "-DLTC_SHA256",
        "-DLTC_SHA512",
        "-DLTC_HASH_HELPERS",
        "-DLTC_HMAC",
        "-DLTC_PKCS_5",
        "-DLTC_FORTUNA",
        "-DLTC_RNG_GET_BYTES",
        "-DLTC_NO_ASM",
        "-DLTC_NO_TEST",
        "-DLTC_NO_FAST",
    ];

    let mut build = cc::Build::new();
    build.warnings(false);
    build.include(src_dir).include(&ltc_include);
    for flag in ltc_flags {
        build.flag(flag);
    }

    build
        .file(src_dir.join(sqlcipher_src::SOURCE_FILE))
        .flag("-DSQLITE_CORE")
        .flag("-DSQLITE_HAS_CODEC")
        .flag("-DSQLCIPHER_CRYPTO_LIBTOMCRYPT")
        .flag("-DSQLITE_TEMP_STORE=2")
        .flag("-DSQLITE_EXTRA_INIT=sqlcipher_extra_init")
        .flag("-DSQLITE_EXTRA_SHUTDOWN=sqlcipher_extra_shutdown")
        .flag("-DSQLITE_DEFAULT_FOREIGN_KEYS=1")
        .flag("-DSQLITE_ENABLE_API_ARMOR")
        .flag("-DSQLITE_ENABLE_FTS5")
        .flag("-DSQLITE_ENABLE_JSON1")
        .flag("-DSQLITE_ENABLE_RTREE")
        .flag("-DSQLITE_THREADSAFE=1")
        .flag("-DSQLITE_USE_URI")
        .flag("-DHAVE_STDINT_H=1");

    for rel in sqlcipher_src::LIBTOMCRYPT_SOURCES {
        build.file(src_dir.join(rel));
    }

    build.compile("sqlcipher");
    println!("cargo:rustc-link-lib=advapi32");
    println!("cargo:rerun-if-changed=build.rs");
}
