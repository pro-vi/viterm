// Test renderer for a disposable release archive. Append to packing.rs
// after renaming its place() to first_fit(). In the same disposable copy,
// call packing::observed(ticket)? after write_body(&mut io, &layout)? in
// renderer.rs. Only these two files and the release label change. To test
// a different window contract, also change the request read limit in
// window_host/control.rs in a third copy.
pub(super) fn place(widths: &[f32], capacities: &[f32], rows: usize) -> Vec<Range<usize>> {
    let original = first_fit(widths, capacities, rows);
    if rows != 2 || widths.len() < 2 || !original[1].is_empty() {
        return original;
    }
    let sum: f32 = widths.iter().sum();
    let mut left = 0.;
    let mut best = sum;
    let mut split = None;
    for (i, &w) in widths[..widths.len() - 1].iter().enumerate() {
        left += w;
        let right = sum - left;
        let delta = (left - right).abs();
        if left <= capacities[0] && right <= capacities[1] && delta < best {
            best = delta;
            split = Some(i + 1);
        }
    }
    match split {
        Some(mid) => {
            vec![0..mid, mid..widths.len()]
        }
        None => original,
    }
}

// This variant is built only in a separate fixture archive. Report each
// *completed* image to the guest and let it withhold the rest of the batch.
pub(super) fn observed(ticket: crate::engine_protocol::FrameTicket) -> anyhow::Result<()> {
    use std::io::Write;
    let exe = std::env::current_exe()?;
    if let Some(root) = exe.ancestors().nth(4) {
        if !root.starts_with("/private/tmp")
            || !root
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|v| v.starts_with("window-engine-"))
            || !root.join("observe-batch").exists()
        {
            return Ok(());
        }
        let dest = root.join(format!("completed-{}", std::process::id()));
        let mut out = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(dest)?;
        writeln!(
            out,
            "{} {} {}",
            ticket.generation, ticket.view, ticket.serial
        )?;
        out.flush()?;
        let until = std::time::Instant::now() + std::time::Duration::from_secs(40);
        while root.join("withhold").exists() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    Ok(())
}
