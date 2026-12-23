# TLS fixtures

A test authority, and two certificates for `cloud.test` that it signed,
in DER. The tests of the HTTP transport (`src/http.rs`) end TLS with
them in a stand-in for a network that inspects TLS. They protect
nothing: `.test` is a name that no real host has, and the key is here
so that a test can use it.

| File | What it is |
|---|---|
| `authority.test.der` | The test authority, a self-signed CA certificate |
| `cloud.test.der` | A server certificate for `cloud.test`, signed by the authority |
| `expired.test.der` | The same certificate, valid in January 2020 only |
| `cloud.test.key.der` | The PKCS #8 key of `cloud.test.der` and `expired.test.der` |

The authority and `cloud.test.der` are valid from 2020 until 2126, so a
machine whose clock is late passes too. The key of the authority was not
kept. To make a new set, with OpenSSL 3.4 or later:

```sh
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
  -keyout authority.key -subj "/CN=Vapor test authority" \
  -not_before 20200101000000Z -not_after 21260101000000Z \
  -addext "basicConstraints=critical,CA:TRUE" \
  -addext "keyUsage=critical,keyCertSign" \
  -outform DER -out authority.test.der
openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
  -keyout cloud.key -subj "/CN=cloud.test" -out cloud.csr
printf '%s\n' 'subjectAltName=DNS:cloud.test' 'extendedKeyUsage=serverAuth' \
  'basicConstraints=critical,CA:FALSE' 'keyUsage=critical,digitalSignature' \
  > cloud.ext
openssl x509 -req -in cloud.csr -CA authority.test.der -CAform DER \
  -CAkey authority.key -extfile cloud.ext \
  -not_before 20200101000000Z -not_after 21260101000000Z \
  -outform DER -out cloud.test.der
openssl x509 -req -in cloud.csr -CA authority.test.der -CAform DER \
  -CAkey authority.key -extfile cloud.ext \
  -not_before 20200101000000Z -not_after 20200201000000Z \
  -outform DER -out expired.test.der
openssl pkcs8 -topk8 -nocrypt -in cloud.key -outform DER -out cloud.test.key.der
rm authority.key cloud.key cloud.csr cloud.ext
```
