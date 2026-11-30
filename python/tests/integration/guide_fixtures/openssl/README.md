# A guide whose page makes a certificate with openssl

```bash
openssl req -x509 \
  -newkey ec \
  -pkeyopt ec_paramgen_curve:P-256 \
  -nodes \
  -subj /CN=app \
  -keyout client-key.pem \
  -out client.pem
```

## Pages

- [Listed](listed.md): a page the list links, which never runs, since the README fails first.
