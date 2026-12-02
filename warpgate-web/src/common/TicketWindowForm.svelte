<script lang="ts">
    import { FormGroup } from '@sveltestrap/sveltestrap'
    import {
        browserTimeZone,
        type ScheduleDayId,
        timeZoneOptions,
        WEEKDAYS,
    } from './ticketWindow'

    type Mode = 'duration' | 'window' | 'weekly'

    interface Props {
        mode?: Mode
        timezone?: string
        durationText?: string
        startCivil?: string
        endCivil?: string
        days?: ScheduleDayId[]
        scheduleStart?: string
        scheduleEnd?: string
        durationError?: string
        hideDurationField?: boolean
    }

    let {
        mode = $bindable('duration'),
        timezone = $bindable(browserTimeZone()),
        durationText = $bindable('8h'),
        startCivil = $bindable(''),
        endCivil = $bindable(''),
        days = $bindable<ScheduleDayId[]>(['mon', 'tue', 'wed', 'thu', 'fri']),
        scheduleStart = $bindable('09:30'),
        scheduleEnd = $bindable('18:00'),
        durationError,
        hideDurationField = false,
    }: Props = $props()

    let zones = $derived(timeZoneOptions(timezone))

    function toggleDay(id: ScheduleDayId) {
        days = days.includes(id)
            ? days.filter(day => day !== id)
            : [...days, id]
    }
</script>

<FormGroup floating label="Access">
    <select class="form-control" bind:value={mode}>
        <option value="duration">Starts when activated</option>
        <option value="window">One-time window</option>
        <option value="weekly">Weekly schedule</option>
    </select>
</FormGroup>

{#if mode === 'duration' && !hideDurationField}
    <FormGroup floating label="Duration">
        <input class="form-control" bind:value={durationText} placeholder="8h">
    </FormGroup>
    {#if durationError}
        <div class="text-danger small mb-2">{durationError}</div>
    {/if}
{:else}
    <FormGroup floating label="Timezone">
        <select class="form-control" bind:value={timezone}>
            {#each zones as zone (zone)}
                <option value={zone}>{zone}</option>
            {/each}
        </select>
    </FormGroup>
    <p class="small text-muted">
        Clock times below are in {timezone}. The end time is exclusive.
    </p>
{/if}

{#if mode === 'window'}
    <FormGroup floating label="Starts">
        <input
            class="form-control"
            type="datetime-local"
            bind:value={startCivil}
        >
    </FormGroup>
    <FormGroup floating label="Ends">
        <input class="form-control" type="datetime-local" bind:value={endCivil}>
    </FormGroup>
{/if}

{#if mode === 'weekly'}
    <div class="mb-2 d-flex flex-wrap gap-2">
        {#each WEEKDAYS as day (day.id)}
            <label class="btn btn-sm btn-outline-secondary mb-0">
                <input
                    type="checkbox"
                    class="me-1"
                    checked={days.includes(day.id)}
                    onchange={() => toggleDay(day.id)}
                >
                {day.label}
            </label>
        {/each}
    </div>
    <div class="d-flex gap-2">
        <FormGroup floating label="From" class="flex-fill">
            <input class="form-control" type="time" bind:value={scheduleStart}>
        </FormGroup>
        <FormGroup floating label="Until" class="flex-fill">
            <input class="form-control" type="time" bind:value={scheduleEnd}>
        </FormGroup>
    </div>
    <FormGroup floating label="Overall end">
        <input class="form-control" type="datetime-local" bind:value={endCivil}>
    </FormGroup>
    <FormGroup floating label="Not before (optional)">
        <input
            class="form-control"
            type="datetime-local"
            bind:value={startCivil}
        >
    </FormGroup>
{/if}
