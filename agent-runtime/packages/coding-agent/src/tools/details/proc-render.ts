import type { AgentActivitySnapshot, CoordinationDetails, JobSnapshot } from "./wait";

export interface ProcReadDetails {
	jobs?: JobSnapshot[];
	agents?: AgentActivitySnapshot[];
	job?: JobSnapshot;
	log?: string;
}

export type ProcWriteDetails = CoordinationDetails;
