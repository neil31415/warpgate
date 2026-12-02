<script lang="ts">
    import {
        browserTimeZone,
        dayLabel,
        formatInZone,
        scheduleClockInZone,
        type WeeklyScheduleInput,
    } from './ticketWindow'

    interface Props {
        validFrom?: Date | null
        validUntil?: Date | null
        timezone?: string | null
        schedule?: WeeklyScheduleInput | null
        durationSeconds?: number | null
    }

    let { validFrom, validUntil, timezone, schedule, durationSeconds }: Props =
        $props()

    let requestZone = $derived(timezone || schedule?.timezone || 'UTC')
    let viewerZone = $derived(browserTimeZone())
    let sameZone = $derived(requestZone === viewerZone)
    let days = $derived(
        (schedule?.days ?? []).map(day => dayLabel(day)).join(', '),
    )
    let viewerClock = $derived(
        schedule ? scheduleClockInZone(schedule, viewerZone) : undefined,
    )
</script>

<div class="small text-muted">
    {#if schedule}
        <div>
            {days}
            {schedule.start}–{schedule.end}
            {schedule.timezone}
        </div>
        {#if viewerClock && !sameZone}
            <div>
                In your timezone ({viewerZone}) today:
                {viewerClock.start}–{viewerClock.end}
            </div>
        {/if}
    {/if}
    {#if validFrom || validUntil}
        <div>
            {#if validFrom}
                {formatInZone(validFrom, requestZone)}
            {:else}
                when activated
            {/if}
            –
            {#if validUntil}
                {formatInZone(validUntil, requestZone)}
            {:else}
                open end
            {/if}
            ({requestZone})
        </div>
        {#if !sameZone && (validFrom || validUntil)}
            <div>
                Your timezone ({viewerZone}):
                {#if validFrom}
                    {formatInZone(validFrom, viewerZone)}
                {:else}
                    when activated
                {/if}
                –
                {#if validUntil}
                    {formatInZone(validUntil, viewerZone)}
                {:else}
                    open end
                {/if}
            </div>
        {/if}
    {:else if durationSeconds && !schedule}
        <div>Starts when activated, for {durationSeconds}s</div>
    {/if}
</div>
