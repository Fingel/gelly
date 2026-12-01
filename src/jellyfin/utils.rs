use crate::i18n;

pub fn format_duration(ticks: u64) -> String {
    // Jellyfin ticks are in 100-nanosecond intervals
    // 1 second = 10,000,000 ticks
    let seconds = ticks / 10_000_000;
    let minutes = seconds / 60;
    let hours = minutes / 60;
    let days = hours / 24;
    let remaining_seconds = seconds % 60;
    if days > 0 {
        let time = format!(
            "{}:{:02}:{:02}",
            hours % 24,
            minutes % 60,
            remaining_seconds
        );
        i18n::ngettext("{days} day, {time}", "{days} days, {time}", days as u32)
            .replace("{days}", &days.to_string())
            .replace("{time}", &time)
    } else if hours > 0 {
        format!("{}:{:02}:{:02}", hours, minutes % 60, remaining_seconds)
    } else {
        format!("{}:{:02}", minutes, remaining_seconds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_duration_days() {
        let ticks = 86400 * 10_000_000;
        assert_eq!(format_duration(ticks), "1 day, 0:00:00");

        let ticks = (86400 + 1) * 10_000_000;
        assert_eq!(format_duration(ticks), "1 day, 0:00:01");
    }

    #[test]
    fn test_format_duration_days_plural() {
        let ticks = 2 * 86400 * 10_000_000;
        assert_eq!(format_duration(ticks), "2 days, 0:00:00");

        let ticks = ((2 * 86400) + 1) * 10_000_000;
        assert_eq!(format_duration(ticks), "2 days, 0:00:01");
    }

    #[test]
    fn test_format_duration_hours_only() {
        let ticks = (3600 + 60 + 3) * 10_000_000;
        assert_eq!(format_duration(ticks), "1:01:03");
    }
}
