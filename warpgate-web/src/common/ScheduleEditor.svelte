<script lang="ts">
    import { FormGroup } from '@sveltestrap/sveltestrap'

    import { WEEKDAYS, type WeekdayId } from './accessWindow'

    interface Props {
        days?: string[]
        from?: string
        to?: string
        timezone?: string
    }

    let {
        days = $bindable<WeekdayId[]>([]),
        from = $bindable('09:30'),
        to = $bindable('18:00'),
        timezone = $bindable(''),
    }: Props = $props()

    function toggle(day: WeekdayId) {
        days = days.includes(day)
            ? days.filter(item => item !== day)
            : [...days, day]
    }
</script>

<fieldset class="mb-3">
    <legend class="form-label mb-2">Days</legend>
    <div class="d-flex flex-wrap gap-2">
        {#each WEEKDAYS as day (day.id)}
            <label class="d-flex align-items-center gap-1 mb-0">
                <input
                    type="checkbox"
                    class="form-check-input mt-0"
                    checked={days.includes(day.id)}
                    onchange={() => toggle(day.id)}
                >
                {day.label}
            </label>
        {/each}
    </div>
    <small class="form-text text-muted">
        An end time earlier than the start crosses midnight. The end minute is
        not included.
    </small>
</fieldset>

<div class="row">
    <div class="col-6">
        <FormGroup floating label="From">
            <input type="time" class="form-control" bind:value={from} required>
        </FormGroup>
    </div>
    <div class="col-6">
        <FormGroup floating label="To">
            <input type="time" class="form-control" bind:value={to} required>
        </FormGroup>
    </div>
</div>

<FormGroup floating label="Schedule timezone">
    <input
        type="text"
        class="form-control"
        bind:value={timezone}
        placeholder="Europe/Berlin"
        required
    >
</FormGroup>
