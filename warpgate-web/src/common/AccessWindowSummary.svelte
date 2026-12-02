<script lang="ts">
    import { formatDurationAsHumantime } from 'common/duration'

    import {
        browserTimeZone,
        formatInstant,
        type ScheduleFields,
        weekdayLabel,
    } from './accessWindow'

    interface Props {
        validFrom?: Date | null
        validUntil?: Date | null
        durationSeconds?: number | null
        timezone?: string | null
        schedule?: ScheduleFields | null
        graceSeconds?: number | null
    }

    let {
        validFrom = null,
        validUntil = null,
        durationSeconds = null,
        timezone = null,
        schedule = null,
        graceSeconds = null,
    }: Props = $props()

    let requestZone = $derived(timezone || schedule?.timezone || null)
    let approverZone = $derived(browserTimeZone())

    function bothZones(date: Date): string {
        const here = formatInstant(date, approverZone)
        if (!requestZone || requestZone === approverZone) {
            return here
        }
        return `${here} · ${formatInstant(date, requestZone)}`
    }
</script>

<div class="small text-muted">
    {#if schedule}
        <div>
            Weekly: {schedule.days.map(weekdayLabel).join(', ')}
            {schedule.from}–{schedule.to}
            {schedule.timezone}
        </div>
    {/if}
    {#if validFrom || validUntil}
        <div>
            {#if validFrom}
                From {bothZones(validFrom)}
            {/if}
            {#if validUntil}
                {validFrom ? 'until' : 'Until'}
                {bothZones(validUntil)}
            {/if}
        </div>
        {#if requestZone && requestZone !== approverZone}
            <div>
                Shown in your timezone ({approverZone}) and {requestZone}.
            </div>
        {/if}
    {:else if durationSeconds}
        <div>
            Starts when activated, then valid for
            {formatDurationAsHumantime(durationSeconds)}.
            {#if graceSeconds}
                Must be activated within
                {formatDurationAsHumantime(graceSeconds)}
                of approval.
            {/if}
        </div>
    {:else if !schedule}
        <div>No fixed end.</div>
    {/if}
</div>
