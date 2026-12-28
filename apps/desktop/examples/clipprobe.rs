fn main() {
    let mut clip = match arboard::Clipboard::new() {
        Ok(c) => c,
        Err(e) => {
            println!("Clipboard::new ERR: {e}");
            return;
        }
    };
    let orig = clip.get_text().unwrap_or_else(|e| {
        println!("get orig ERR: {e}");
        String::new()
    });
    println!(
        "orig_len={} orig_prefix={:?}",
        orig.len(),
        &orig.chars().take(20).collect::<String>()
    );
    let marker = "MAOSHAN_CLIP_TEST_12345";
    match clip.set_text(marker.to_string()) {
        Ok(()) => println!("set ok"),
        Err(e) => println!("set ERR: {e}"),
    }
    match clip.get_text() {
        Ok(t) => println!("get_after_set={t:?} match={}", t == marker),
        Err(e) => println!("get_after_set ERR: {e}"),
    }
    // restore original
    let _ = clip.set_text(orig);
    println!("restored");
}
