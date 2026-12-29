# Test certificates

The TLS tests in [`src/http.rs`](../../src/http.rs) use these. `localhost.key.der` protects nothing: only the tests trust
`ca.der`, whose own key was thrown away. All are valid for 100 years. To make new ones, run this here:

```sh
curve="-newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes"
openssl req -x509 $curve -days 36500 -subj "/CN=LINA test CA" \
  -addext "keyUsage=critical,keyCertSign" -keyout ca.key -outform DER -out ca.der
openssl req -x509 $curve -days 36500 -subj "/CN=localhost" -CA ca.der -CAkey ca.key \
  -addext "basicConstraints=critical,CA:FALSE" -addext "subjectAltName=DNS:localhost" \
  -keyout localhost.key -outform DER -out localhost.der
openssl pkcs8 -topk8 -nocrypt -in localhost.key -outform DER -out localhost.key.der
rm ca.key localhost.key
```
