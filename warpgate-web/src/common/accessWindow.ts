/** Civil time in an IANA zone, and how a ticket window is shown to people. */

export const WEEKDAYS = [
    { id: 'mon', label: 'Mon' },
    { id: 'tue', label: 'Tue' },
    { id: 'wed', label: 'Wed' },
    { id: 'thu', label: 'Thu' },
    { id: 'fri', label: 'Fri' },
    { id: 'sat', label: 'Sat' },
    { id: 'sun', label: 'Sun' },
] as const

export type WeekdayId = (typeof WEEKDAYS)[number]['id']

export interface ScheduleFields {
    days: WeekdayId[]
    from: string
    to: string
    timezone: string
}

export function browserTimeZone(): string {
    return Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC'
}

export function formatInstant(date: Date, timeZone: string): string {
    return new Intl.DateTimeFormat(undefined, {
        timeZone,
        weekday: 'short',
        year: 'numeric',
        month: 'short',
        day: 'numeric',
        hour: '2-digit',
        minute: '2-digit',
        timeZoneName: 'short',
    }).format(date)
}

export function weekdayLabel(day: string): string {
    return WEEKDAYS.find(item => item.id === day)?.label ?? day
}

/** Interpret `YYYY-MM-DDTHH:mm` as wall time in `timeZone` and return UTC. */
export function civilToUtc(
    localValue: string,
    timeZone: string,
): Date | undefined {
    const match = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})$/.exec(localValue)
    if (!match) {
        return undefined
    }
    const year = Number(match[1])
    const month = Number(match[2])
    const day = Number(match[3])
    const hour = Number(match[4])
    const minute = Number(match[5])
    if ([year, month, day, hour, minute].some(Number.isNaN)) {
        return undefined
    }
    const utcGuess = Date.UTC(year, month - 1, day, hour, minute)
    const adjusted = utcGuess - zoneOffsetMs(new Date(utcGuess), timeZone)
    return new Date(utcGuess - zoneOffsetMs(new Date(adjusted), timeZone))
}

function zoneOffsetMs(instant: Date, timeZone: string): number {
    const parts = new Intl.DateTimeFormat('en-US', {
        timeZone,
        hourCycle: 'h23',
        year: 'numeric',
        month: '2-digit',
        day: '2-digit',
        hour: '2-digit',
        minute: '2-digit',
        second: '2-digit',
    }).formatToParts(instant)
    const value = (type: Intl.DateTimeFormatPartTypes) =>
        Number(parts.find(part => part.type === type)?.value)
    const asUtc = Date.UTC(
        value('year'),
        value('month') - 1,
        value('day'),
        value('hour'),
        value('minute'),
        value('second'),
    )
    return asUtc - instant.getTime()
}
