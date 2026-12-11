export type Json = null | boolean | number | string | Json[] | { [key: string]: Json };
export type Content = { format: "markdown"; value: string } | { format: "json"; value: Json };
export interface TypeVersion { id: string; version: number }
export interface ItemInput { title: string; content: Content; tags?: string[]; content_type?: TypeVersion | null }
export interface ItemSummary {
  id: string;
  revision: number;
  title: string;
  tags: string[];
  content_type: TypeVersion | null;
  created_at: string;
  updated_at: string;
  archived_at?: string;
}
export interface Item extends ItemSummary { content: Content }
export interface Page<T> { items: T[]; next_cursor: string | null }
export interface PageOptions { cursor?: string; limit?: number }
export interface ItemListOptions extends PageOptions { q?: string; archived?: boolean; contentTypeId?: string }
export interface Field { key: string; type: "text" | "number" | "boolean" | "choice" | "reference"; required?: boolean; choices?: string[] }
export interface TypeInput { name: string; fields: Field[] }
export interface ContentTypeSummary extends TypeVersion { name: string; created_at: string }
export interface ContentType extends ContentTypeSummary { fields: Field[] }
export class StowpotError extends Error {
  constructor(status: number, details?: { message?: string; code?: string; field?: string });
  readonly status: number;
  readonly code?: string;
  readonly field?: string;
}
export class Stowpot {
  constructor(options: { baseUrl: string; token: string; timeoutMs?: number });
  listItems(options?: ItemListOptions): Promise<Page<ItemSummary>>;
  getItem(id: string, options?: { revision?: number }): Promise<Item>;
  createItem(item: ItemInput, options?: { idempotencyKey?: string }): Promise<Item>;
  reviseItem(id: string, expectedRevision: number, item: ItemInput): Promise<Item>;
  archiveItem(id: string): Promise<Item>;
  restoreItem(id: string): Promise<Item>;
  listContentTypes(options?: PageOptions): Promise<Page<ContentTypeSummary>>;
  getContentType(id: string, options?: { version?: number }): Promise<ContentType>;
  createContentType(schema: TypeInput): Promise<ContentType>;
  reviseContentType(id: string, expectedVersion: number, schema: TypeInput): Promise<ContentType>;
}
