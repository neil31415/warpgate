/** Civil-time helpers for ticket windows. Instants are UTC; schedules are local. */

export const WEEKDAYS = [
    { id: 'mon', label: 'Mon' },
    { id: 'tue', label: 'Tue' },
    { id: 'wed', label: 'Wed' },
    { id: 'thu', label: 'Thu' },
    { id: 'fri', label: 'Fri' },
    { id: 'sat', label: 'Sat' },
    { id: 'sun', label: 'Sun' },
] as const

export type ScheduleDayId = (typeof WEEKDAYS)[number]['id']

export interface WeeklyScheduleInput {
    days: ScheduleDayId[]
    start: string
    end: string
    timezone: string
}

export const COMMON_TIMEZONES = [
    'UTC',
    'Europe/London',
    'Europe/Berlin',
    'Europe/Paris',
    'Europe/Amsterdam',
    'Europe/Madrid',
    'Europe/Rome',
    'Europe/Warsaw',
    'Europe/Athens',
    'Europe/Istanbul',
    'Africa/Cairo',
    'Africa/Johannesburg',
    'Asia/Dubai',
    'Asia/Kolkata',
    'Asia/Bangkok',
    'Asia/Singapore',
    'Asia/Hong_Kong',
    'Asia/Shanghai',
    'Asia/Tokyo',
    'Asia/Seoul',
    'Australia/Sydney',
    'Pacific/Auckland',
    'America/Sao_Paulo',
    'America/New_York',
    'America/Chicago',
    'America/Denver',
    'America/Los_Angeles',
    'America/Toronto',
    'America/Mexico_City',
]

export function browserTimeZone(): string {
    try {
        return Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC'
    } catch {
        return 'UTC'
    }
}

export function timeZoneOptions(selected?: string): string[] {
    const zones = new Set<string>(COMMON_TIMEZONES)
    const browser = browserTimeZone()
    zones.add(browser)
    if (selected) {
        zones.add(selected)
    }
    return [...zones]
}

/** `YYYY-MM-DDTHH:mm` in `timeZone`, or undefined when that civil time does not exist. */
export function civilToDate(civil: string, timeZone: string): Date | undefined {
    const match = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})$/.exec(civil)
    if (!match) {
        return undefined
    }
    const year = Number(match[1])
    const month = Number(match[2])
    const day = Number(match[3])
    const hour = Number(match[4])
    const minute = Number(match[5])
    if (
        month < 1 ||
        month > 12 ||
        day < 1 ||
        day > 31 ||
        hour > 23 ||
        minute > 59
    ) {
        return undefined
    }
    try {
        const utcGuess = Date.UTC(year, month - 1, day, hour, minute, 0)
        const first = zoneOffsetMs(utcGuess, timeZone)
        let instant = utcGuess - first
        const second = zoneOffsetMs(instant, timeZone)
        if (second !== first) {
            instant = utcGuess - second
        }
        if (formatCivil(instant, timeZone) !== civil) {
            return undefined
        }
        return new Date(instant)
    } catch {
        return undefined
    }
}

export function formatCivil(utcMs: number, timeZone: string): string {
    try {
        const get = part(utcMs, timeZone)
        const hour = get('hour') === '24' ? '00' : get('hour')
        return `${get('year')}-${get('month')}-${get('day')}T${hour}:${get('minute')}`
    } catch {
        return ''
    }
}

export function formatInZone(date: Date, timeZone: string): string {
    try {
        return new Intl.DateTimeFormat(undefined, {
            timeZone,
            dateStyle: 'medium',
            timeStyle: 'short',
        }).format(date)
    } catch {
        return date.toISOString()
    }
}

export function formatTimeInZone(date: Date, timeZone: string): string {
    try {
        return new Intl.DateTimeFormat(undefined, {
            timeZone,
            hour: '2-digit',
            minute: '2-digit',
        }).format(date)
    } catch {
        return date.toISOString()
    }
}

export function dayLabel(id: string): string {
    return WEEKDAYS.find(day => day.id === id)?.label ?? id
}

/** Today's schedule clock times as seen in `viewerZone`. */
export function scheduleClockInZone(
    schedule: WeeklyScheduleInput,
    viewerZone: string,
): { start: string; end: string } | undefined {
    const today = formatCivil(Date.now(), schedule.timezone).slice(0, 10)
    const start = civilToDate(`${today}T${schedule.start}`, schedule.timezone)
    const end = civilToDate(`${today}T${schedule.end}`, schedule.timezone)
    if (!start || !end) {
        return undefined
    }
    return {
        start: formatTimeInZone(start, viewerZone),
        end: formatTimeInZone(end, viewerZone),
    }
}

function part(
    utcMs: number,
    timeZone: string,
): (type: Intl.DateTimeFormatPartTypes) => string {
    const parts = new Intl.DateTimeFormat('en-CA', {
        timeZone,
        hourCycle: 'h23',
        year: 'numeric',
        month: '2-digit',
        day: '2-digit',
        hour: '2-digit',
        minute: '2-digit',
        second: '2-digit',
    }).formatToParts(new Date(utcMs))
    return type => parts.find(item => item.type === type)?.value ?? ''
}

function zoneOffsetMs(utcMs: number, timeZone: string): number {
    const get = part(utcMs, timeZone)
    const hour = get('hour') === '24' ? 0 : Number(get('hour'))
    const asUtc = Date.UTC(
        Number(get('year')),
        Number(get('month')) - 1,
        Number(get('day')),
        hour,
        Number(get('minute')),
        Number(get('second')),
    )
    return asUtc - utcMs
}
