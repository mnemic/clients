# The sample database

The fixtures' sample database, with a temporal collection whose current version's validity a page must leave as it found it, which a fixture guide's README makes and the guide test makes again in a database of its own to compare their catalogs.

## The setup script

```sql
BEGIN MIGRATION 0;

CREATE COLLECTION [Fixture].[Notes] WITH SCHEMA (
  [Id] INT32 PRIMARY KEY,
  [Text] STRING NOT NULL
);

CREATE COLLECTION [Fixture].[Rates] (Temporal: TRUE) WITH SCHEMA ([Id] INT32 PRIMARY KEY, [Rate] INT32 NOT NULL);

COMMIT MIGRATION;
```

## The data

```sql
INSERT INTO [Fixture].[Notes] (
  ([Id]: 1, [Text]: 'first'),
  ([Id]: 2, [Text]: 'second')
);

INSERT INTO [Fixture].[Rates] (([Id]: 1, [Rate]: 5) VALID FROM '2026-01-01T00:00:00Z');
```
