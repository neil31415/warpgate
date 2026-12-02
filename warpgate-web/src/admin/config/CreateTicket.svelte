<script lang="ts">
    import { Alert, FormGroup } from '@sveltestrap/sveltestrap'
    import {
        api,
        type Role,
        type Target,
        type TicketAndSecret,
        type User,
    } from 'admin/lib/api'
    import AsyncButton from 'common/AsyncButton.svelte'
    import { browserTimeZone, type WeekdayId } from 'common/accessWindow'
    import ConnectionInstructions from 'common/ConnectionInstructions.svelte'
    import { stringifyError } from 'common/errors'
    import { handleReauthError } from 'common/reauth'
    import ScheduleEditor from 'common/ScheduleEditor.svelte'
    import { TargetKind } from 'gateway/lib/api'
    import { link } from 'svelte-spa-router'
    import { firstBy } from 'thenby'

    let error: string | null = $state(null)
    let targets: Target[] | undefined = $state()
    let users: User[] | undefined = $state()
    let selectedTarget: Target | undefined = $state()
    let selectedUser: User | undefined = $state()
    let selectedExpiry: string | undefined = $state()
    let selectedStart: string | undefined = $state()
    let selectedNumberOfUses: number | undefined = $state()
    let roles: Role[] | undefined = $state()
    let selectedRole: Role | undefined = $state()
    let useSchedule = $state(false)
    let scheduleDays = $state<WeekdayId[]>(['mon', 'tue', 'wed', 'thu', 'fri'])
    let scheduleFrom = $state('09:30')
    let scheduleTo = $state('18:00')
    let scheduleZone = $state(browserTimeZone())
    let result: TicketAndSecret | undefined = $state()
    let selectedDescription: string = $state('')

    async function load() {
        ;[targets, users, roles] = await Promise.all([
            api.getTargets(),
            api.getUsers(),
            api.getRoles(),
        ])
        targets.sort(firstBy('name'))
        users.sort(firstBy('username'))
    }

    load().catch(async e => {
        error = await stringifyError(e)
    })

    async function create() {
        if (!selectedTarget || !selectedUser) {
            return
        }
        try {
            result = await api.createTicket({
                createTicketRequest: {
                    userId: selectedUser.id,
                    targetId: selectedTarget.id,
                    expiry: selectedExpiry
                        ? new Date(selectedExpiry)
                        : undefined,
                    validFrom: selectedStart
                        ? new Date(selectedStart)
                        : undefined,
                    schedule: useSchedule
                        ? {
                              days: scheduleDays,
                              from: scheduleFrom,
                              to: scheduleTo,
                              timezone: scheduleZone.trim(),
                          }
                        : undefined,
                    roleId: selectedRole?.id,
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

            <FormGroup floating label="Starts (optional)">
                <input
                    type="datetime-local"
                    bind:value={selectedStart}
                    class="form-control"
                >
            </FormGroup>

            <FormGroup floating label="Expiry (optional)">
                <input
                    type="datetime-local"
                    bind:value={selectedExpiry}
                    class="form-control"
                >
            </FormGroup>

            {#if roles?.length}
                <FormGroup floating label="Limit to role (optional)">
                    <select bind:value={selectedRole} class="form-control">
                        <option value={undefined}>No role limit</option>
                        {#each roles as role (role.id)}
                            <option value={role}>{role.name}</option>
                        {/each}
                    </select>
                </FormGroup>
            {/if}

            <label class="d-flex align-items-center gap-2 mb-3">
                <input type="checkbox" bind:checked={useSchedule}>
                Weekly schedule
            </label>
            {#if useSchedule}
                <ScheduleEditor
                    bind:days={scheduleDays}
                    bind:from={scheduleFrom}
                    bind:to={scheduleTo}
                    bind:timezone={scheduleZone}
                />
                <small class="d-block text-muted mb-3">
                    Connections outside the schedule are rejected. The expiry
                    above is the overall end and is required.
                </small>
            {/if}

            <FormGroup floating label="Number of uses (optional)">
                <input
                    type="number"
                    min="1"
                    bind:value={selectedNumberOfUses}
                    class="form-control"
                >
            </FormGroup>

            <AsyncButton color="primary" click={create}>
                Create ticket
            </AsyncButton>
        </div>
    {/if}
</div>
