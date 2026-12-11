//! A built-in table of the world's most used time zones: their current POSIX rules (so
//! that zones resolve on hosts with no IANA database, such as Android apps) and their
//! English names (for `Date.prototype.toString` and `timeZoneName`).
//!
//! The rules are the ones in force today; historical changes need the host database,
//! which is preferred whenever it is present.

use crate::temporal::tz::{TimeZone, Zone};

/// One zone family: its IANA ids, current POSIX rule, and English long and short names
/// (standard, daylight). An empty short name means "GMT+H:MM" is used.
pub struct ZoneInfo {
    pub ids: &'static [&'static str],
    pub posix: &'static str,
    pub std_long: &'static str,
    pub dst_long: &'static str,
    pub std_short: &'static str,
    pub dst_short: &'static str,
}

const fn z(
    ids: &'static [&'static str],
    posix: &'static str,
    std_long: &'static str,
    dst_long: &'static str,
    std_short: &'static str,
    dst_short: &'static str,
) -> ZoneInfo {
    ZoneInfo { ids, posix, std_long, dst_long, std_short, dst_short }
}

pub static ZONES: &[ZoneInfo] = &[
    z(&["UTC", "Etc/UTC", "Etc/UCT", "UCT", "Etc/Universal", "Universal", "Etc/Zulu", "Zulu"], "UTC0", "Coordinated Universal Time", "", "UTC", ""),
    z(&["GMT", "Etc/GMT", "Etc/Greenwich", "Greenwich", "Etc/GMT0", "GMT0", "Africa/Abidjan", "Africa/Accra", "Africa/Dakar", "Atlantic/Reykjavik"], "GMT0", "Greenwich Mean Time", "", "GMT", ""),
    // North America
    z(
        &["America/New_York", "US/Eastern", "EST5EDT", "America/Detroit", "America/Toronto", "America/Montreal", "America/Nassau", "America/Indiana/Indianapolis", "America/Indianapolis", "America/Kentucky/Louisville", "America/Louisville"],
        "EST5EDT,M3.2.0,M11.1.0",
        "Eastern Standard Time",
        "Eastern Daylight Time",
        "EST",
        "EDT",
    ),
    z(
        &["America/Chicago", "US/Central", "CST6CDT", "America/Winnipeg", "America/Indiana/Knox", "America/Menominee"],
        "CST6CDT,M3.2.0,M11.1.0",
        "Central Standard Time",
        "Central Daylight Time",
        "CST",
        "CDT",
    ),
    z(&["America/Mexico_City", "America/Monterrey", "America/Merida", "America/Guatemala", "America/Costa_Rica", "America/El_Salvador", "America/Tegucigalpa", "America/Managua", "America/Regina"], "CST6", "Central Standard Time", "", "CST", ""),
    z(
        &["America/Denver", "US/Mountain", "MST7MDT", "America/Edmonton", "America/Boise", "America/Ciudad_Juarez"],
        "MST7MDT,M3.2.0,M11.1.0",
        "Mountain Standard Time",
        "Mountain Daylight Time",
        "MST",
        "MDT",
    ),
    z(&["America/Phoenix", "US/Arizona", "MST", "America/Hermosillo", "America/Creston"], "MST7", "Mountain Standard Time", "", "MST", ""),
    z(
        &["America/Los_Angeles", "US/Pacific", "PST8PDT", "America/Vancouver", "America/Tijuana"],
        "PST8PDT,M3.2.0,M11.1.0",
        "Pacific Standard Time",
        "Pacific Daylight Time",
        "PST",
        "PDT",
    ),
    z(&["America/Anchorage", "US/Alaska", "America/Juneau"], "AKST9AKDT,M3.2.0,M11.1.0", "Alaska Standard Time", "Alaska Daylight Time", "AKST", "AKDT"),
    z(&["Pacific/Honolulu", "US/Hawaii", "HST"], "HST10", "Hawaii-Aleutian Standard Time", "", "HST", ""),
    z(&["America/Halifax", "Canada/Atlantic", "Atlantic/Bermuda", "America/Moncton"], "AST4ADT,M3.2.0,M11.1.0", "Atlantic Standard Time", "Atlantic Daylight Time", "AST", "ADT"),
    z(&["America/Puerto_Rico", "America/Santo_Domingo", "America/Barbados", "America/Martinique", "America/Port_of_Spain"], "AST4", "Atlantic Standard Time", "", "AST", ""),
    z(&["America/St_Johns", "Canada/Newfoundland"], "NST3:30NDT,M3.2.0,M11.1.0", "Newfoundland Standard Time", "Newfoundland Daylight Time", "", ""),
    z(&["America/Havana", "Cuba"], "CST5CDT,M3.2.0/0,M11.1.0/1", "Cuba Standard Time", "Cuba Daylight Time", "", ""),
    z(&["America/Jamaica", "America/Panama", "America/Cancun", "EST"], "EST5", "Eastern Standard Time", "", "EST", ""),
    // South America
    z(&["America/Sao_Paulo", "Brazil/East", "America/Fortaleza", "America/Recife", "America/Bahia", "America/Belem"], "<-03>3", "Brasilia Standard Time", "", "", ""),
    z(&["America/Argentina/Buenos_Aires", "America/Buenos_Aires", "America/Argentina/Cordoba", "America/Cordoba"], "<-03>3", "Argentina Standard Time", "", "", ""),
    z(&["America/Montevideo"], "<-03>3", "Uruguay Standard Time", "", "", ""),
    z(&["America/Bogota"], "<-05>5", "Colombia Standard Time", "", "", ""),
    z(&["America/Lima"], "<-05>5", "Peru Standard Time", "", "", ""),
    z(&["America/Guayaquil"], "<-05>5", "Ecuador Time", "", "", ""),
    z(&["America/Caracas"], "<-04>4", "Venezuela Time", "", "", ""),
    z(&["America/La_Paz"], "<-04>4", "Bolivia Time", "", "", ""),
    z(&["America/Santiago", "Chile/Continental"], "<-04>4<-03>,M9.1.6/24,M4.1.6/24", "Chile Standard Time", "Chile Summer Time", "", ""),
    z(&["America/Asuncion"], "<-03>3", "Paraguay Time", "", "", ""),
    // Europe
    z(&["Europe/London", "GB", "Europe/Belfast", "Europe/Jersey", "Europe/Guernsey", "Europe/Isle_of_Man"], "GMT0BST,M3.5.0/1,M10.5.0", "Greenwich Mean Time", "British Summer Time", "GMT", ""),
    z(&["Europe/Dublin", "Eire"], "IST-1GMT0,M10.5.0,M3.5.0/1", "Irish Standard Time", "Greenwich Mean Time", "", "GMT"),
    z(&["Europe/Lisbon", "Portugal", "Atlantic/Madeira", "Atlantic/Canary", "Atlantic/Faroe", "WET"], "WET0WEST,M3.5.0/1,M10.5.0", "Western European Standard Time", "Western European Summer Time", "", ""),
    z(
        &[
            "Europe/Paris", "Europe/Berlin", "Europe/Madrid", "Europe/Rome", "Europe/Amsterdam", "Europe/Brussels", "Europe/Vienna", "Europe/Stockholm", "Europe/Oslo",
            "Europe/Copenhagen", "Europe/Warsaw", "Europe/Prague", "Europe/Budapest", "Europe/Zurich", "Europe/Belgrade", "Europe/Bratislava", "Europe/Ljubljana",
            "Europe/Zagreb", "Europe/Sarajevo", "Europe/Skopje", "Europe/Luxembourg", "Europe/Monaco", "Europe/Malta", "Europe/Andorra", "Europe/Tirane",
            "Europe/Gibraltar", "Europe/Vaduz", "Europe/San_Marino", "Europe/Vatican", "Europe/Podgorica", "Africa/Ceuta", "Arctic/Longyearbyen", "CET", "MET", "Poland",
        ],
        "CET-1CEST,M3.5.0,M10.5.0/3",
        "Central European Standard Time",
        "Central European Summer Time",
        "",
        "",
    ),
    z(&["Africa/Lagos", "Africa/Kinshasa", "Africa/Luanda", "Africa/Douala", "Africa/Algiers", "Africa/Tunis", "Africa/Ndjamena", "Africa/Niamey"], "WAT-1", "West Africa Standard Time", "", "", ""),
    z(
        &["Europe/Athens", "Europe/Helsinki", "Europe/Kyiv", "Europe/Kiev", "Europe/Bucharest", "Europe/Sofia", "Europe/Riga", "Europe/Tallinn", "Europe/Vilnius", "Europe/Mariehamn", "Europe/Uzhgorod", "Europe/Zaporozhye", "Asia/Nicosia", "Europe/Nicosia", "EET"],
        "EET-2EEST,M3.5.0/3,M10.5.0/4",
        "Eastern European Standard Time",
        "Eastern European Summer Time",
        "",
        "",
    ),
    z(&["Europe/Chisinau"], "EET-2EEST,M3.5.0,M10.5.0/3", "Eastern European Standard Time", "Eastern European Summer Time", "", ""),
    z(&["Africa/Cairo", "Egypt"], "EET-2EEST,M4.5.5/0,M10.5.4/24", "Eastern European Standard Time", "Eastern European Summer Time", "", ""),
    z(&["Europe/Kaliningrad", "Africa/Tripoli", "Libya"], "EET-2", "Eastern European Standard Time", "", "", ""),
    z(&["Africa/Johannesburg", "Africa/Maseru", "Africa/Mbabane"], "SAST-2", "South Africa Standard Time", "", "", ""),
    z(&["Africa/Maputo", "Africa/Harare", "Africa/Lusaka", "Africa/Lubumbashi", "Africa/Kigali", "Africa/Blantyre", "Africa/Gaborone", "Africa/Khartoum", "Africa/Juba", "Africa/Windhoek"], "CAT-2", "Central Africa Time", "", "", ""),
    z(&["Africa/Nairobi", "Africa/Addis_Ababa", "Africa/Dar_es_Salaam", "Africa/Kampala", "Africa/Mogadishu", "Africa/Djibouti", "Africa/Asmara", "Indian/Antananarivo"], "EAT-3", "East Africa Time", "", "", ""),
    z(&["Europe/Istanbul", "Asia/Istanbul", "Turkey"], "<+03>-3", "", "", "", ""),
    z(&["Europe/Moscow", "W-SU", "Europe/Simferopol", "Europe/Kirov", "Europe/Volgograd", "Europe/Minsk"], "MSK-3", "Moscow Standard Time", "", "", ""),
    // Middle East and South Asia
    z(&["Asia/Jerusalem", "Asia/Tel_Aviv", "Israel"], "IST-2IDT,M3.4.4/26,M10.5.0", "Israel Standard Time", "Israel Daylight Time", "", ""),
    z(&["Asia/Beirut"], "EET-2EEST,M3.5.0/0,M10.5.0/0", "Eastern European Standard Time", "Eastern European Summer Time", "", ""),
    z(&["Asia/Amman", "Asia/Damascus"], "<+03>-3", "", "", "", ""),
    z(&["Asia/Riyadh", "Asia/Kuwait", "Asia/Baghdad", "Asia/Qatar", "Asia/Bahrain", "Asia/Aden"], "<+03>-3", "Arabian Standard Time", "", "", ""),
    z(&["Asia/Tehran", "Iran"], "<+0330>-3:30", "Iran Standard Time", "", "", ""),
    z(&["Asia/Dubai", "Asia/Muscat"], "<+04>-4", "Gulf Standard Time", "", "", ""),
    z(&["Asia/Baku"], "<+04>-4", "Azerbaijan Standard Time", "", "", ""),
    z(&["Asia/Tbilisi"], "<+04>-4", "Georgia Standard Time", "", "", ""),
    z(&["Asia/Yerevan"], "<+04>-4", "Armenia Standard Time", "", "", ""),
    z(&["Asia/Kabul"], "<+0430>-4:30", "Afghanistan Time", "", "", ""),
    z(&["Asia/Karachi"], "PKT-5", "Pakistan Standard Time", "", "", ""),
    z(&["Asia/Tashkent", "Asia/Samarkand"], "<+05>-5", "Uzbekistan Standard Time", "", "", ""),
    z(&["Asia/Yekaterinburg"], "<+05>-5", "Yekaterinburg Standard Time", "", "", ""),
    z(&["Indian/Maldives"], "<+05>-5", "Maldives Time", "", "", ""),
    z(&["Asia/Kolkata", "Asia/Calcutta", "Asia/Colombo"], "IST-5:30", "India Standard Time", "", "", ""),
    z(&["Asia/Kathmandu", "Asia/Katmandu"], "<+0545>-5:45", "Nepal Time", "", "", ""),
    z(&["Asia/Dhaka", "Asia/Dacca"], "<+06>-6", "Bangladesh Standard Time", "", "", ""),
    z(&["Asia/Thimphu"], "<+06>-6", "Bhutan Time", "", "", ""),
    z(&["Asia/Almaty", "Asia/Bishkek"], "<+05>-5", "", "", "", ""),
    z(&["Asia/Yangon", "Asia/Rangoon"], "<+0630>-6:30", "Myanmar Time", "", "", ""),
    // East and Southeast Asia, Oceania
    z(&["Asia/Bangkok", "Asia/Ho_Chi_Minh", "Asia/Saigon", "Asia/Phnom_Penh", "Asia/Vientiane"], "<+07>-7", "Indochina Time", "", "", ""),
    z(&["Asia/Jakarta", "Asia/Pontianak"], "WIB-7", "Western Indonesia Time", "", "", ""),
    z(&["Asia/Novosibirsk", "Asia/Krasnoyarsk"], "<+07>-7", "", "", "", ""),
    z(&["Asia/Shanghai", "Asia/Chongqing", "Asia/Chungking", "Asia/Harbin", "Asia/Urumqi", "PRC", "Asia/Macau"], "CST-8", "China Standard Time", "", "", ""),
    z(&["Asia/Hong_Kong", "Hongkong"], "HKT-8", "Hong Kong Standard Time", "", "", ""),
    z(&["Asia/Taipei", "ROC"], "CST-8", "Taipei Standard Time", "", "", ""),
    z(&["Asia/Singapore", "Singapore"], "<+08>-8", "Singapore Standard Time", "", "", ""),
    z(&["Asia/Kuala_Lumpur", "Asia/Kuching"], "<+08>-8", "Malaysia Time", "", "", ""),
    z(&["Asia/Manila"], "PST-8", "Philippine Standard Time", "", "", ""),
    z(&["Asia/Makassar", "Asia/Ujung_Pandang"], "WITA-8", "Central Indonesia Time", "", "", ""),
    z(&["Australia/Perth", "Australia/West"], "AWST-8", "Australian Western Standard Time", "", "", ""),
    z(&["Asia/Irkutsk", "Asia/Ulaanbaatar"], "<+08>-8", "", "", "", ""),
    z(&["Asia/Tokyo", "Japan"], "JST-9", "Japan Standard Time", "", "", ""),
    z(&["Asia/Seoul", "ROK"], "KST-9", "Korean Standard Time", "", "", ""),
    z(&["Asia/Pyongyang"], "KST-9", "Korean Standard Time", "", "", ""),
    z(&["Asia/Jayapura"], "WIT-9", "Eastern Indonesia Time", "", "", ""),
    z(&["Australia/Darwin", "Australia/North"], "ACST-9:30", "Australian Central Standard Time", "", "", ""),
    z(&["Australia/Adelaide", "Australia/South", "Australia/Broken_Hill"], "ACST-9:30ACDT,M10.1.0,M4.1.0/3", "Australian Central Standard Time", "Australian Central Daylight Time", "", ""),
    z(&["Australia/Brisbane", "Australia/Queensland", "Australia/Lindeman"], "AEST-10", "Australian Eastern Standard Time", "", "", ""),
    z(
        &["Australia/Sydney", "Australia/Melbourne", "Australia/Canberra", "Australia/ACT", "Australia/NSW", "Australia/Victoria", "Australia/Hobart", "Australia/Tasmania"],
        "AEST-10AEDT,M10.1.0,M4.1.0/3",
        "Australian Eastern Standard Time",
        "Australian Eastern Daylight Time",
        "",
        "",
    ),
    z(&["Pacific/Guam", "Pacific/Saipan"], "ChST-10", "Chamorro Standard Time", "", "", ""),
    z(&["Pacific/Port_Moresby"], "<+10>-10", "Papua New Guinea Time", "", "", ""),
    z(&["Asia/Vladivostok"], "<+10>-10", "", "", "", ""),
    z(&["Pacific/Noumea", "Pacific/Guadalcanal"], "<+11>-11", "", "", "", ""),
    z(&["Pacific/Auckland", "NZ", "Antarctica/McMurdo"], "NZST-12NZDT,M9.5.0,M4.1.0/3", "New Zealand Standard Time", "New Zealand Daylight Time", "", ""),
    z(&["Pacific/Fiji"], "<+12>-12", "Fiji Standard Time", "", "", ""),
    z(&["Pacific/Tongatapu"], "<+13>-13", "Tonga Standard Time", "", "", ""),
    z(&["Pacific/Apia"], "<+13>-13", "Apia Standard Time", "", "", ""),
    z(&["Pacific/Kiritimati"], "<+14>-14", "Line Islands Time", "", "", ""),
    z(&["Pacific/Pago_Pago", "Pacific/Samoa", "US/Samoa"], "SST11", "Samoa Standard Time", "", "", ""),
    z(&["Atlantic/Azores"], "<-01>1<+00>,M3.5.0/0,M10.5.0/1", "Azores Standard Time", "Azores Summer Time", "", ""),
    z(&["Atlantic/Cape_Verde"], "<-01>1", "Cape Verde Standard Time", "", "", ""),
    z(&["America/Noronha"], "<-02>2", "Fernando de Noronha Standard Time", "", "", ""),
    z(&["Africa/Casablanca", "Africa/El_Aaiun"], "<+01>-1", "", "", "", ""),
];

/// The table entry for an IANA id (case-insensitive).
pub fn find(id: &str) -> Option<(&'static str, &'static ZoneInfo)> {
    for info in ZONES {
        for name in info.ids {
            if name.eq_ignore_ascii_case(id) {
                return Some((name, info));
            }
        }
    }
    None
}

fn zone_ids(tz: &TimeZone) -> Option<(&str, &str)> {
    match tz {
        TimeZone::Named { id, primary, .. } => Some((id, primary)),
        TimeZone::Offset(_) => None,
    }
}

/// Whether daylight-saving time is in force at `tv` in `tz`: the offset then is larger
/// than the smaller of the offsets in mid-January and mid-July of that year.
pub fn is_dst(tz: &TimeZone, tv: f64) -> bool {
    let TimeZone::Named { zone: Zone::Rules(_), .. } = tz else { return false };
    let Some(f) = super::time::Fields::of(tv) else { return false };
    let jan = super::time::from_fields([f.year as f64, 0.0, 15.0, 12.0, 0.0, 0.0, 0.0]);
    let jul = super::time::from_fields([f.year as f64, 6.0, 15.0, 12.0, 0.0, 0.0, 0.0]);
    let std = super::time::offset_ms(tz, jan).min(super::time::offset_ms(tz, jul));
    super::time::offset_ms(tz, tv) > std
}

/// The English long name of `tz` at `tv`, as `Date.prototype.toString` shows it.
pub fn long_name(tz: &TimeZone, tv: f64) -> Option<String> {
    let (id, primary) = zone_ids(tz)?;
    let (_, info) = find(id).or_else(|| find(primary))?;
    let dst = is_dst(tz, tv);
    let name = if dst && !info.dst_long.is_empty() { info.dst_long } else { info.std_long };
    (!name.is_empty()).then(|| name.to_string())
}

/// The English short name (`PST`, `GMT+5:30`), as `timeZoneName: "short"` shows it.
pub fn short_name(tz: &TimeZone, tv: f64) -> String {
    if let Some((id, primary)) = zone_ids(tz)
        && let Some((_, info)) = find(id).or_else(|| find(primary))
    {
        let dst = is_dst(tz, tv);
        let name = if dst { info.dst_short } else { info.std_short };
        if !name.is_empty() {
            return name.to_string();
        }
    }
    gmt_offset_name(super::time::offset_ms(tz, tv), false)
}

/// `GMT+5:30` (short) or `GMT+05:30` (long); `GMT` for a zero offset.
pub fn gmt_offset_name(off_ms: f64, long: bool) -> String {
    let mins = (off_ms / 60_000.0) as i64;
    if mins == 0 {
        return "GMT".into();
    }
    let sign = if mins < 0 { '-' } else { '+' };
    let a = mins.abs();
    match (long, a % 60) {
        (true, m) => format!("GMT{sign}{:02}:{m:02}", a / 60),
        (false, 0) => format!("GMT{sign}{}", a / 60),
        (false, m) => format!("GMT{sign}{}:{m:02}", a / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_rule_parses_and_ids_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for info in ZONES {
            assert!(crate::temporal::tz::parse_posix_tz(info.posix).is_some(), "bad rule {}", info.posix);
            for id in info.ids {
                assert!(seen.insert(id.to_ascii_lowercase()), "duplicate id {id}");
            }
        }
    }

    #[test]
    fn names() {
        assert_eq!(find("asia/calcutta").unwrap().1.std_long, "India Standard Time");
        assert_eq!(gmt_offset_name(19_800_000.0, false), "GMT+5:30");
        assert_eq!(gmt_offset_name(-18_000_000.0, false), "GMT-5");
        assert_eq!(gmt_offset_name(-18_000_000.0, true), "GMT-05:00");
        assert_eq!(long_name(&TimeZone::utc(), 0.0).unwrap(), "Coordinated Universal Time");
    }
}
