// Types and thin invoke wrappers for employee memory notes (FOR-38). No UI yet: FOR-39.
import { invoke } from "@tauri-apps/api/core";

/**
 * Written only by the human and sent with the employee's work items. Limits: 50 notes,
 * 2 KiB each, 24 KiB per employee (UTF-8 bytes). Credential-looking text is refused.
 */
export type MemoryNote = {
  id: number;
  employee_id: number;
  content: string;
  created_at: number;
  updated_at: number;
};

export const addMemoryNote = (employeeId: number, content: string) =>
  invoke<MemoryNote>("add_memory_note", { employeeId, content });

export const editMemoryNote = (id: number, content: string) =>
  invoke<MemoryNote>("edit_memory_note", { id, content });

export const deleteMemoryNote = (id: number) => invoke<MemoryNote>("delete_memory_note", { id });

/** Oldest first, the order they enter the prompt. */
export const listMemoryNotes = (employeeId: number) =>
  invoke<MemoryNote[]>("list_memory_notes", { employeeId });
