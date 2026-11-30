// SPDX-License-Identifier: Apache-2.0
import { readFile } from 'node:fs/promises';
import { connect, isBlank, parseConnectionUrl, type ConnectOptions } from '@mnemic/client';
import { readCatalog } from './catalog.ts';
import { generate, type Selection } from './generate.ts';

export { catalogCollection, catalogEnum, catalogField, catalogType, readCatalog } from './catalog.ts';
export type { Catalog, CatalogCollection, CatalogEnum, CatalogEnumMember, CatalogField, CatalogType } from './catalog.ts';
export { generate } from './generate.ts';
export type { Selection } from './generate.ts';

/** Connects to a database, reads its catalog through MQL and returns the TypeScript the selection asks for. */
export async function generateFromServer(url: string | URL, selection: Selection = {}, options: ConnectOptions = {}): Promise<string> {
  // A database name blank by the protocol's white space opens a server-level connection, which holds no catalog.
  if (isBlank(parseConnectionUrl(url).database)) {
    throw new TypeError('Code generation reads one database; the URL names none.');
  }
  const connection = await connect(url, { heartbeatInterval: 0, ...options });
  try {
    return generate(await readCatalog(connection), selection);
  } finally {
    await connection.close();
  }
}

/** Whether a file holds exactly the generated text; a file that does not exist does not. */
export async function isCurrent(path: string, generated: string): Promise<boolean> {
  try {
    return (await readFile(path, 'utf8')) === generated;
  } catch (error) {
    if ((error as { code?: string }).code === 'ENOENT') {
      return false;
    }
    throw error;
  }
}
