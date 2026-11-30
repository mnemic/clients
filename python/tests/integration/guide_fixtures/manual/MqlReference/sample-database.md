# The sample database

## The setup script

```sql
BEGIN MIGRATION 0;

CREATE COLLECTION [Shop].[Products] WITH SCHEMA (
  [Sku] STRING PRIMARY KEY,
  [Name] STRING NOT NULL
);

COMMIT MIGRATION;
```

## The data

```sql
INSERT INTO [Shop].[Products] (([Sku]: 'ELE-2001', [Name]: 'Aurora headphones'));
```
