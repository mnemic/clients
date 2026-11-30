// SPDX-License-Identifier: Apache-2.0
// The tree a catalog's flat `Fields` list describes: each entry after its parent, nested object fields under `Parent.`, an
// array's innermost object fields under one `[]` per level, and subtype fields marked with their subtype.
import type { CatalogField } from './catalog.ts';
import { sameName } from './names.ts';

/** One field, with the fields nested in it. */
export interface FieldNode {
  readonly field: CatalogField;
  /** An object's base fields, or the fields of an array's innermost object elements. */
  readonly children: FieldNode[];
  /** The extension fields of each subtype of a polymorphic object or of an array's polymorphic elements, by subtype. */
  readonly extensions: Map<string, FieldNode[]>;
}

/** A level's fields: the base fields and, for a polymorphic level, each subtype's extension fields. */
export interface FieldTree {
  readonly fields: FieldNode[];
  readonly extensions: Map<string, FieldNode[]>;
}

function addTo(list: Map<string, FieldNode[]>, subType: string, node: FieldNode): void {
  const nodes = list.get(subType);
  if (nodes === undefined) {
    list.set(subType, [node]);
  } else {
    nodes.push(node);
  }
}

/**
 * Builds the tree of a `Fields` list, refusing an entry whose parent the list does not hold. A field carries the subtype that
 * declares it, and so does every field nested in it: a field of its parent's subtype is one of its parent's own fields, and a
 * field of another subtype is an extension field of its parent, a polymorphic object or array of them, for that subtype.
 */
export function buildTree(fields: readonly CatalogField[]): FieldTree {
  const tree: FieldTree = { fields: [], extensions: new Map() };
  const byPath = new Map<string, FieldNode>();
  /** The last field listed at each path, whatever its subtype: the parent of an extension field of a subtype's own field. */
  const latest = new Map<string, FieldNode>();
  for (const field of fields) {
    const node: FieldNode = { field, children: [], extensions: new Map() };
    const path = field.fieldPath;
    if (path === field.fieldName) {
      if (field.subType === null) {
        tree.fields.push(node);
      } else {
        addTo(tree.extensions, field.subType, node);
      }
    } else {
      const suffix = `.${field.fieldName}`;
      if (!path.endsWith(suffix)) {
        throw new TypeError(`The catalog field path '${path}' does not end with its name '${field.fieldName}'.`);
      }
      let parentPath = path.slice(0, -suffix.length);
      let levels = 0;
      while (parentPath.endsWith('[]')) {
        parentPath = parentPath.slice(0, -2);
        levels++;
      }
      // Two subtypes may each declare a field of one name, so a path is looked up within the subtype first, then among the base
      // fields, and then, for an extension field of a polymorphic field another subtype declares, at the path alone.
      const parent = byPath.get(key(field.subType, parentPath)) ?? byPath.get(key(null, parentPath)) ?? latest.get(parentPath);
      if (parent === undefined) {
        throw new TypeError(`The catalog lists '${path}' before its parent '${parentPath}'.`);
      }
      const expected = parent.field.fieldType === 'ARRAY' ? (parent.field.arrayDimensions ?? 1) : 0;
      if (levels !== expected) {
        throw new TypeError(`The catalog field path '${path}' does not match the ${expected} array level(s) of '${parentPath}'.`);
      }
      // An extension field is filed under its subtype as the polymorphic parent declares it, which the types are written by.
      const declared =
        field.subType === null || !parent.field.isPolymorphic
          ? undefined
          : parent.field.subTypes.find((subType) => sameName(subType, field.subType ?? ''));
      if (field.subType === parent.field.subType) {
        parent.children.push(node);
      } else if (declared !== undefined) {
        addTo(parent.extensions, declared, node);
      } else {
        // A field the types written from the tree would leave out is refused, never dropped.
        throw new TypeError(
          `The catalog lists '${path}' of ${field.subType === null ? 'no subtype' : `the subtype '${field.subType}'`} under '${parentPath}', which holds no such field.`,
        );
      }
    }
    byPath.set(key(field.subType, path), node);
    latest.set(path, node);
  }
  return tree;
}

/**
 * The key of a field by its subtype and its path, one for each pair: a name may hold any character, `]` and `.` included, so the
 * two are joined as JSON, never by a separator a name could hold.
 */
function key(subType: string | null, path: string): string {
  return JSON.stringify([subType, path]);
}
