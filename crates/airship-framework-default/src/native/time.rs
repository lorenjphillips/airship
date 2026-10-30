use serde_json::Value;

pub fn timestamp(value: &Value) -> f64 {
    if let Some(number) = value.as_f64() {
        return number;
    }
    parse(value.as_str().unwrap_or("")).unwrap_or(0.0)
}
fn parse(value: &str) -> Option<f64> {
    let (date, clock) = value.split_once('T').or_else(|| value.split_once(' '))?;
    let mut date = date.split('-').map(str::parse::<i64>);
    let year = date.next()?.ok()?;
    let month = date.next()?.ok()?;
    let day = date.next()?.ok()?;
    let offset_at = clock
        .char_indices()
        .find(|(i, c)| *i > 0 && matches!(c, '+' | '-' | 'Z'))
        .map_or(clock.len(), |(i, _)| i);
    let (clock, zone) = clock.split_at(offset_at);
    let mut clock = clock.split(':').map(str::parse::<f64>);
    let seconds = clock.next()?.ok()? * 3600.0 + clock.next()?.ok()? * 60.0 + clock.next()?.ok()?;
    let offset = if zone == "Z" || zone.is_empty() {
        0.0
    } else {
        let sign = if zone.starts_with('-') { -1.0 } else { 1.0 };
        let (hours, minutes) = zone.get(1..)?.split_once(':')?;
        sign * (hours.parse::<f64>().ok()? * 3600.0 + minutes.parse::<f64>().ok()? * 60.0)
    };
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let y = year - era * 400;
    let m = month + if month > 2 { -3 } else { 9 };
    let days = era * 146097 + y * 365 + y / 4 - y / 100 + (153 * m + 2) / 5 + day - 1 - 719468;
    Some((days as f64 * 86400.0 + seconds - offset).trunc())
}
pub fn since(now: f64) -> String {
    let total_micros = ((now - 86400.0) * 1_000_000.0).round_ties_even() as i64;
    let seconds = total_micros.div_euclid(1_000_000);
    let days = seconds.div_euclid(86400) + 719468;
    let era = days.div_euclid(146097);
    let day = days - era * 146097;
    let year = (day - day / 1460 + day / 36524 - day / 146096) / 365;
    let doy = day - (365 * year + year / 4 - year / 100);
    let month = (5 * doy + 2) / 153;
    let d = doy - (153 * month + 2) / 5 + 1;
    let m = month + if month < 10 { 3 } else { -9 };
    let y = year + era * 400 + i64::from(m <= 2);
    let t = seconds.rem_euclid(86400);
    let micros = total_micros.rem_euclid(1_000_000);
    let fraction = if micros == 0 {
        String::new()
    } else {
        format!(".{micros:06}")
    };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}{fraction}+00:00",
        t / 3600,
        t / 60 % 60,
        t % 60
    )
}
