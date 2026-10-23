fn main() {
    let src = vec![7u8; 1_000_000];
    let c = zstd::bulk::compress(&src, 3).unwrap();
    let d = zstd::bulk::decompress(&c, src.len()).unwrap();
    println!(
        "[zstd] 1МБ нулей → {} байт сжатых, roundtrip: {}",
        c.len(),
        d == src
    );
}
