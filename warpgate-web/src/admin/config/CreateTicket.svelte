<script lang="ts">
    import { Alert, FormGroup } from '@sveltestrap/sveltestrap'
    import {
        api,
        type Target,
        type TicketAndSecret,
        type User,
    } from 'admin/lib/api'
    import AsyncButton from 'common/AsyncButton.svelte'
    import ConnectionInstructions from 'common/ConnectionInstructions.svelte'
    import { stringifyError } from 'common/errors'
    import { handleReauthError } from 'common/reauth'
    import TicketWindowForm from 'common/TicketWindowForm.svelte'
    import type { ScheduleDayId } from 'common/ticketWindow'
    import { browserTimeZone, civilToDate } from 'common/ticketWindow'
    import { TargetKind } from 'gateway/lib/api'
    import { link } from 'svelte-spa-router'
    import { firstBy } from 'thenby'

    let error: string | null = $state(null)
    let targets: Target[] | undefined = $state()
    let users: User[] | undefined = $state()
    let selectedTarget: Target | undefined = $state()
    let selectedUser: User | undefined = $state()
    let selectedExpiry: string | undefined = $state()
    let selectedNumberOfUses: number | undefined = $state()
    let result: TicketAndSecret | undefined = $state()
    let selectedDescription: string = $state('')
    let accessMode = $state<'duration' | 'window' | 'weekly'>('duration')
    let timezone = $state(browserTimeZone())
    let startCivil = $state('')
    let endCivil = $state('')
    let scheduleDays = $state<ScheduleDayId[]>([
        'mon',
        'tue',
        'wed',
        'thu',
        'fri',
    ])
    let scheduleStart = $state('09:30')
    let scheduleEnd = $state('18:00')

    async function load() {
        ;[targets, users] = await Promise.all([
            api.getTargets(),
            api.getUsers(),
        ])
        targets.sort(firstBy('name'))
        users.sort(firstBy('username'))
    }

    load().catch(async e => {
        error = await stringifyError(e)
    })

    let formError = $derived.by(() => {
        if (accessMode === 'duration') {
            return undefined
        }
        const endMissing = !endCivil
        const endInvalid = !!endCivil && !civilToDate(endCivil, timezone)
        const startInvalid = !!startCivil && !civilToDate(startCivil, timezone)
        if (accessMode === 'window') {
            if (!startCivil || endMissing) {
                return 'Choose a start and an end'
            }
            if (startInvalid || endInvalid) {
                return `That time does not exist in ${timezone} (daylight-saving gap)`
            }
            return undefined
        }
        if (endMissing) {
            return 'A weekly schedule needs an overall end'
        }
        if (endInvalid || startInvalid) {
            return `That time does not exist in ${timezone} (daylight-saving gap)`
        }
        if (!scheduleDays.length) {
            return 'Select at least one day'
        }
        if (scheduleEnd <= scheduleStart) {
            return 'The daily window must end after it starts'
        }
        return undefined
    })

    async function create() {
        if (formError) {
            error = formError
            return
        }
        if (!selectedTarget || !selectedUser) {
            return
        }
        try {
            const expiry =
                accessMode === 'duration'
                    ? selectedExpiry
                        ? new Date(selectedExpiry)
                        : undefined
                    : endCivil
                      ? civilToDate(endCivil, timezone)
                      : undefined
            const validFrom =
                accessMode === 'duration'
                    ? undefined
                    : startCivil
                      ? civilToDate(startCivil, timezone)
                      : undefined
            result = await api.createTicket({
                createTicketRequest: {
                    userId: selectedUser.id,
                    targetId: selectedTarget.id,
                    expiry,
                    validFrom,
                    timezone: accessMode === 'duration' ? undefined : timezone,
                    schedule:
                        accessMode === 'weekly'
                            ? {
                                  days: scheduleDays,
                                  start: scheduleStart,
                                  end: scheduleEnd,
                                  timezone,
                              }
                            : undefined,
                    numberOfUses: selectedNumberOfUses,
                    description: selectedDescription,
                },
            })
        } catch (err) {
            if (await handleReauthError(err)) {
                return
            }
            error = await stringifyError(err)
        }
    }
</script>

<div class="container-max-md">
    {#if error}
        <Alert color="danger">{error}</Alert>
    {/if}

    {#if result}
        <div class="page-summary-bar">
            <h1>ticket created</h1>
        </div>

        <Alert color="warning" fade={false} class="mb-3">
            The secret is only shown once - you won't be able to see it again.
        </Alert>

        {#if selectedTarget && selectedUser}
            <ConnectionInstructions
                targetName={selectedTarget.name}
                targetKind={selectedTarget.options.kind}
                username={selectedUser.username}
                targetExternalHost={selectedTarget.options.kind === 'Http'
                    ? selectedTarget.options.externalHost
                    : undefined}
                ticketSecret={result.secret}
                targetDefaultDatabaseName={selectedTarget.options.kind ===
                    TargetKind.MySql ||
                selectedTarget.options.kind === TargetKind.Postgres
                    ? selectedTarget.options.defaultDatabaseName
                    : undefined}
            />
        {/if}

        <a class="btn btn-secondary" href="/manage/tickets" use:link>Done</a>
    {:else}
        <div class="narrow-page">
            <div class="page-summary-bar">
                <h1>create an access ticket</h1>
            </div>

            {#if users}
                <FormGroup floating label="Authorize as user">
                    <select bind:value={selectedUser} class="form-control">
                        {#each users as user (user.id)}
                            <option value={user}>
                                {user.username}
                            </option>
                        {/each}
                    </select>
                </FormGroup>
            {/if}

            {#if targets}
                <FormGroup floating label="Target">
                    <select bind:value={selectedTarget} class="form-control">
                        {#each targets as target (target.id)}
                            <option value={target}>
                                {target.name}
                            </option>
                        {/each}
                    </select>
                </FormGroup>
            {/if}

            <FormGroup floating label="Description">
                <input
                    type="text"
                    bind:value={selectedDescription}
                    class="form-control"
                    placeholder="Optional description"
                >
            </FormGroup>

            {#if accessMode === 'duration'}
                <FormGroup floating label="Expiry (optional)">
                    <input
                        type="datetime-local"
                        bind:value={selectedExpiry}
                        class="form-control"
                    >
                </FormGroup>
            {/if}
            <TicketWindowForm
                bind:mode={accessMode}
                bind:timezone
                bind:startCivil
                bind:endCivil
                bind:days={scheduleDays}
                bind:scheduleStart
                bind:scheduleEnd
                hideDurationField
            />
            {#if accessMode === 'duration'}
                <p class="small text-muted">
                    Leave the schedule on "Starts when activated" and set an
                    expiry for the existing one-shot ticket. A weekly schedule
                    needs an overall end.
                </p>
            {/if}

            <FormGroup floating label="Number of uses (optional)">
                <input
                    type="number"
                    min="1"
                    bind:value={selectedNumberOfUses}
                    class="form-control"
                >
            </FormGroup>

            {#if formError}
                <p class="text-danger small">{formError}</p>
            {/if}

            <AsyncButton color="primary" click={create} disabled={!!formError}>
                Create ticket
            </AsyncButton>
        </div>
    {/if}
</div>
