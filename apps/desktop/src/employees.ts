// Types and thin invoke wrappers for employees (FOR-36). No UI yet: FOR-39 builds it.
import { invoke } from "@tauri-apps/api/core";

/** A persistent identity of one project. Not a process, session or model. */
export type Employee = {
  id: number;
  project_id: number;
  name: string;
  role_id: string;
  role_version: number;
  created_at: number;
};

export const hireEmployee = (projectId: number, name: string, roleId: string, roleVersion: number) =>
  invoke<Employee>("hire_employee", { projectId, name, roleId, roleVersion });

/** Newest first. */
export const listEmployees = (projectId: number) => invoke<Employee[]>("list_employees", { projectId });

export const removeEmployee = (id: number) => invoke<Employee>("remove_employee", { id });
