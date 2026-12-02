import {
    faBan,
    faCheck,
    faClock,
    faHourglassEnd,
    faXmark,
    type IconDefinition,
} from '@fortawesome/free-solid-svg-icons'
import { TicketRequestStatus } from 'admin/lib/api'

export function statusIcon(status: TicketRequestStatus): IconDefinition {
    return (
        {
            [TicketRequestStatus.Pending]: faClock,
            [TicketRequestStatus.Approved]: faCheck,
            [TicketRequestStatus.Denied]: faXmark,
            [TicketRequestStatus.Revoked]: faBan,
            [TicketRequestStatus.Expired]: faHourglassEnd,
        }[status] ?? faClock
    )
}

export function statusColor(status: TicketRequestStatus): string {
    return (
        {
            [TicketRequestStatus.Pending]: 'text-warning',
            [TicketRequestStatus.Approved]: 'text-success',
            [TicketRequestStatus.Denied]: 'text-danger',
            [TicketRequestStatus.Revoked]: 'text-danger',
            [TicketRequestStatus.Expired]: 'text-muted',
        }[status] ?? 'text-muted'
    )
}
