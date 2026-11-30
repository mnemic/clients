# The sample database

The fixture guides' sample database, which each README's collections program creates.

## The setup script

```sql
BEGIN MIGRATION 0;

CREATE COLLECTION [Fixture].[Things] WITH SCHEMA (
  [Id] INT32 PRIMARY KEY,
  [Name] STRING NOT NULL
);

CREATE COLLECTION [Fixture].[Rates] (Temporal: TRUE) WITH SCHEMA (
  [Id] INT32 PRIMARY KEY,
  [Rate] INT32 NOT NULL
);

COMMIT MIGRATION;
```

## The data

```sql
INSERT INTO [Fixture].[Things] (([Id]: 1, [Name]: 'first'), ([Id]: 2, [Name]: 'second'));

INSERT INTO [Fixture].[Rates] (([Id]: 1, [Rate]: 5) VALID FROM '2026-01-01T00:00:00Z');
```
