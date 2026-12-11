import { exec } from "node:child_process";

export function archiveReport(name: string): void {
  compress(`/var/reports/${name}`);
}

function compress(path: string): void {
  exec(`tar czf ${path}.tgz ${path}`);
}

export function archiveReportById(id: number): void {
  compressById(id);
}

function compressById(id: number): void {
  exec(`tar czf /var/reports/${id}.tgz /var/reports/${id}`);
}
