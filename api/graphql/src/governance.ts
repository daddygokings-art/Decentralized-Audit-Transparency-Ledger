import type { Role } from "./auth";

export interface GovernanceRecord {
  action: string;
  caller: string;
  oldValue: string | null;
  newValue: string | null;
  timestamp: number;
  approvedBy: string[];
  requiredApprovals: number;
  status: "approved" | "pending" | "rejected";
}

export interface RoleAssignmentRecord {
  address: string;
  role: Role;
  grantedAt: number;
  grantedBy: string;
}

export interface CapConfigRecord {
  globalMaxLogs: number;
  eventMaxLogs: Record<string, number>;
}

const records: GovernanceRecord[] = [];
const assignments = new Map<string, RoleAssignmentRecord>();
let caps: CapConfigRecord = { globalMaxLogs: 0, eventMaxLogs: {} };

function nowSeconds(): number {
  return Math.floor(Date.now() / 1000);
}

function assertCap(value: number, label: string): void {
  if (!Number.isInteger(value) || value < 0) {
    throw new Error(`${label} must be a non-negative integer`);
  }
}

export function recordGovernanceAction(input: {
  action: string;
  caller: string;
  oldValue?: string;
  newValue?: string;
}): GovernanceRecord {
  const record: GovernanceRecord = {
    action: input.action,
    caller: input.caller,
    oldValue: input.oldValue ?? null,
    newValue: input.newValue ?? null,
    timestamp: nowSeconds(),
    approvedBy: [input.caller],
    requiredApprovals: 1,
    status: "approved",
  };
  records.push(record);
  return { ...record, approvedBy: [...record.approvedBy] };
}

export function listGovernanceRecords(
  types?: string[] | null,
  limit = 50,
  offset = 0,
): GovernanceRecord[] {
  const filtered = types && types.length > 0
    ? records.filter((record) => types.includes(record.action))
    : records;
  return filtered
    .slice(Math.max(0, offset), Math.max(0, offset) + Math.max(0, limit))
    .map((record) => ({ ...record, approvedBy: [...record.approvedBy] }));
}

export function assignRole(address: string, role: Role, grantedBy: string): RoleAssignmentRecord {
  if (!address.trim()) throw new Error("address is required");
  const assignment = { address, role, grantedAt: nowSeconds(), grantedBy };
  assignments.set(address, assignment);
  recordGovernanceAction({ action: "assign_role", caller: grantedBy, newValue: `${address}:${role}` });
  return { ...assignment };
}

export function revokeRole(address: string, caller: string): boolean {
  const removed = assignments.delete(address);
  if (removed) {
    recordGovernanceAction({ action: "revoke_role", caller, oldValue: address });
  }
  return removed;
}

export function getRoleAssignments(): RoleAssignmentRecord[] {
  return [...assignments.values()]
    .sort((a, b) => a.address.localeCompare(b.address))
    .map((assignment) => ({ ...assignment }));
}

export function getCaps(): CapConfigRecord {
  return { globalMaxLogs: caps.globalMaxLogs, eventMaxLogs: { ...caps.eventMaxLogs } };
}

export function setGlobalCap(globalMaxLogs: number, caller: string): CapConfigRecord {
  assertCap(globalMaxLogs, "globalMaxLogs");
  const oldValue = String(caps.globalMaxLogs);
  caps = { ...caps, globalMaxLogs };
  recordGovernanceAction({ action: "set_global_max_logs", caller, oldValue, newValue: String(globalMaxLogs) });
  return getCaps();
}

export function setEventCap(eventType: string, eventMaxLogs: number, caller: string): CapConfigRecord {
  if (!eventType.trim()) throw new Error("eventType is required");
  assertCap(eventMaxLogs, "eventMaxLogs");
  const oldValue = caps.eventMaxLogs[eventType];
  caps = { ...caps, eventMaxLogs: { ...caps.eventMaxLogs, [eventType]: eventMaxLogs } };
  recordGovernanceAction({
    action: "set_event_max_logs",
    caller,
    oldValue: oldValue == null ? undefined : String(oldValue),
    newValue: `${eventType}:${eventMaxLogs}`,
  });
  return getCaps();
}

export function removeEventCap(eventType: string, caller: string): CapConfigRecord {
  const oldValue = caps.eventMaxLogs[eventType];
  const eventMaxLogs = { ...caps.eventMaxLogs };
  delete eventMaxLogs[eventType];
  caps = { ...caps, eventMaxLogs };
  if (oldValue != null) {
    recordGovernanceAction({ action: "remove_event_cap", caller, oldValue: `${eventType}:${oldValue}` });
  }
  return getCaps();
}

export function resetGovernance(): void {
  records.length = 0;
  assignments.clear();
  caps = { globalMaxLogs: 0, eventMaxLogs: {} };
}
