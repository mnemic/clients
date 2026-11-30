# The sample database

The fixtures' sample database, which a sampled fixture's README makes and the guide test makes again in a database of its own to compare their catalogs.

## The setup script

```sql
BEGIN MIGRATION 0;

CREATE COLLECTION [Fixture].[Notes] WITH SCHEMA ([Id] INT32 PRIMARY KEY);

COMMIT MIGRATION;
```

## The data

```sql
INSERT INTO [Fixture].[Notes] ([Id]: 1);
```
