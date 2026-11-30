# The sample database

The fixtures' sample database, which a fixture guide's README makes and the guide test makes again in a database of its own to compare their catalogs. It sits where the manual's `MqlReference/sample-database.md` sits for a guide, two folders above it.

## The setup script

```sql
BEGIN MIGRATION 0;

CREATE COLLECTION [Fixture].[Notes] WITH SCHEMA (
  [Id] INT32 PRIMARY KEY,
  [Text] STRING NOT NULL
);

COMMIT MIGRATION;
```

## The data

```sql
INSERT INTO [Fixture].[Notes] (
  ([Id]: 1, [Text]: 'first'),
  ([Id]: 2, [Text]: 'second')
);
```
