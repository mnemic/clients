# The sample database

The fixtures' sample database, which a fixture guide's README makes and the guide test makes again in a database of its own to compare their catalogs. It holds a collection, an enum and a secondary index, so a fixture can differ from it in each, and a temporal collection, whose current version's validity a page must leave as it found it.

## The setup script

```sql
BEGIN MIGRATION 0;

CREATE ENUM [Fixture].[Size] (INT32) VALUES (1 = 'Small', 2 = 'Large');

CREATE COLLECTION [Fixture].[Items] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [Name] STRING NOT NULL);

CREATE INDEX ON [Fixture].[Items] ([Name]);

CREATE COLLECTION [Fixture].[Rates] (Temporal: TRUE) WITH SCHEMA ([Id] INT32 PRIMARY KEY, [Rate] INT32 NOT NULL);

COMMIT MIGRATION;
```

## The data

```sql
INSERT INTO [Fixture].[Items] ([Id]: 1, [Name]: 'one');

INSERT INTO [Fixture].[Rates] (([Id]: 1, [Rate]: 5) VALID FROM '2026-01-01T00:00:00Z');
```
