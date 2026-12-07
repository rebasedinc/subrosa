# TLS test certificates

`make.sh` made each file with OpenSSL 4.0.3 on 2026-10-22: run it in this directory to make them again. Each key is
P-256. The keys of the two roots are not kept.

- `ca.pem`: the root `ts test ca`, from 2026 to 2126.
- `leaf.key`: the key of each leaf.
- `localhost.pem`: `localhost`, from `ca.pem`, from 2026 to 2126.
- `expired.pem`: `localhost`, from `ca.pem`, from 2020 to 2021.
- `other-host.pem`: `other.test`, from `ca.pem`.
- `stranger.pem`: `localhost`, from `stranger-ca.pem`, a root that no test trusts.
- `brief.pem`: `localhost`, from `ca.pem`, from 2026-10-01 to 2027-10-01. macOS refuses a leaf of more than 398 days
  before it checks the root, so the test of the verifier of the host takes this leaf.
- `tampered.pem`: `localhost.pem` with the last bit of its signature flipped.

`openssl verify -CAfile ca.pem` accepts `localhost.pem`, `brief.pem`, and `other-host.pem`, and refuses the others.

`chains/` holds the chain that each origin served on 2026-10-22, leaf first, from
`openssl s_client -connect <host>:443 -servername <host> -showcerts`:

- `index.crates.io.pem`: an RSA leaf under GlobalSign Atlas R3 DV TLS CA 2025 Q4, to GlobalSign Root CA - R3.
- `static.crates.io.pem`: an RSA leaf under GlobalSign Atlas R46 DV TLS CA 2026 Q3, to GlobalSign Root R46, which
  R3 also signs.
- `github.com.pem`: a P-256 leaf under Sectigo Public Server Authentication CA DV E36, to Root E46, which USERTrust
  ECC also signs. The leaf expires on 2026-11-29.

The tests check them at 2026-10-22T00:00:00Z against the store of the host.

The two answers of an origin with TLS 1.2 alone are the bytes that OpenSSL 4.0.3 sent on 2026-10-22, through a TCP
proxy that recorded them. The origin was
`openssl s_server -www -tls1_2 -accept 127.0.0.1:44312 -cert localhost.pem -key leaf.key -naccept 1`:

- `tls12-alert.bin`: the answer to the ClientHello of
  `sr lock --set index=https://localhost:<proxy port>/ --set tls-roots=ca.pem`, which offers only TLS 1.3. It is the
  fatal alert `protocol_version` (7 bytes), and `sr` gave SR7002.
- `tls12-hello.bin`: the first flight to `openssl s_client -tls1_2 -servername localhost`, a client that offers TLS
  1.2: the records of ServerHello, Certificate, ServerKeyExchange, and ServerHelloDone (the first 579 bytes).

`revocation/make.sh` made the files of `revocation/` with OpenSSL 4.0.3 on 2026-10-23: run it in that directory to
make them again. Each key is P-256, and no key is kept. Each certificate holds from 2026 to 2036, and each leaf names
`localhost`.

- `root.pem`: the root `ts test revocation root`.
- `intermediate.pem`: `ts test revocation intermediate`, from `root.pem`.
- `good.pem` and `revoked.pem`: leaves from `root.pem`, with the CRL distribution point
  `http://127.0.0.1:47913/root.crl`.
- `unknown.pem`: a leaf from `intermediate.pem`, then `intermediate.pem`, with the distribution point
  `http://127.0.0.1:47913/intermediate.crl`, which no file holds.
- `root.crl`: the CRL of `root.pem`, which revokes `revoked.pem` and holds until 2035.

`openssl verify -crl_check -CAfile root.pem -CRLfile root.crl` accepts `good.pem`, refuses `revoked.pem` as revoked,
and with `-untrusted intermediate.pem` refuses `unknown.pem` because no CRL of its issuer exists.
