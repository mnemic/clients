// SPDX-License-Identifier: Apache-2.0
// The catalog every client's generator is tested on: python/tests/data/codegen_catalog.json, which the Python client's live test
// records from the golden setup and owns, and which this package reads and never writes. Its entries are the system collections'
// rows keyed by their own columns, so the functions that read a live server's rows read them here too.
import { readFileSync } from 'node:fs';
import type { MqlObject } from '@mnemic/client';
import { catalogCollection, catalogEnum, catalogType, type Catalog } from '../../src/index.ts';

/** Where the recorded catalog is. */
export const SHARED_CATALOG: URL = new URL('../../../../../python/tests/data/codegen_catalog.json', import.meta.url);

interface Recording {
  readonly serverVersion: string;
  readonly database: string;
  readonly schemaLevel: number;
  readonly collections: readonly MqlObject[];
  readonly enums: readonly MqlObject[];
  readonly types: readonly MqlObject[];
}

/** The recorded catalog, as `readCatalog` reads a server's. */
export function sharedCatalog(): Catalog {
  const recording = JSON.parse(readFileSync(SHARED_CATALOG, 'utf8')) as Recording;
  return {
    serverVersion: recording.serverVersion,
    database: recording.database,
    schemaLevel: recording.schemaLevel,
    collections: recording.collections.map(catalogCollection),
    enums: recording.enums.map(catalogEnum),
    types: recording.types.map(catalogType),
  };
}
