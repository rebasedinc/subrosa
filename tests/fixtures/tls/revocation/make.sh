set -e
O=${OPENSSL:-openssl} # 3.4 or later, for -not_before
# Each CRL distribution point names this port, so a test can count each fetch.
P=http://127.0.0.1:47913
key() { $O genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out "$1.key"; }
sign() { # name common-name extensions issuer-cert issuer-key
  printf '%b' "$3" > ext.cnf
  $O req -new -key "$1.key" -subj "/CN=$2" -out "$1.csr"
  $O x509 -req -in "$1.csr" -CA "$4" -CAkey "$5" -set_serial "0x$(printf %s "$1" | $O dgst -sha256 -r | cut -c1-16)" \
    -not_before 20260101000000Z -not_after 20360101000000Z -extfile ext.cnf -sha256 -out "$1.pem"
  rm -f "$1.csr" ext.cnf
}
ca='basicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\nsubjectKeyIdentifier=hash\n'
leaf='subjectAltName=DNS:localhost\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\nauthorityKeyIdentifier=keyid\n'
key root
printf '%b' "$ca" > ext.cnf
$O req -new -key root.key -subj "/CN=ts test revocation root" -out root.csr
$O x509 -req -in root.csr -signkey root.key -not_before 20260101000000Z -not_after 20360101000000Z -extfile ext.cnf \
  -sha256 -out root.pem
rm -f root.csr ext.cnf
key intermediate
sign intermediate "ts test revocation intermediate" "${ca}authorityKeyIdentifier=keyid\ncrlDistributionPoints=URI:$P/root.crl\n" \
  root.pem root.key
for name in good revoked unknown; do key "$name"; done
sign good localhost "${leaf}crlDistributionPoints=URI:$P/root.crl\n" root.pem root.key
sign revoked localhost "${leaf}crlDistributionPoints=URI:$P/root.crl\n" root.pem root.key
# The intermediate publishes no CRL, so the state of this leaf is unknown. Its chain is leaf first.
sign unknown localhost "${leaf}crlDistributionPoints=URI:$P/intermediate.crl\n" intermediate.pem intermediate.key
cat intermediate.pem >> unknown.pem
# The CRL of the root revokes `revoked.pem`, and holds until 2036.
mkdir db && : > db/index.txt && echo 01 > db/crlnumber
printf '[ca]\ndefault_ca=root\n[root]\ndatabase=db/index.txt\ncrlnumber=db/crlnumber\ndefault_md=sha256\n' > ca.cnf
printf 'crl_extensions=crl\n[crl]\nauthorityKeyIdentifier=keyid\n' >> ca.cnf
$O ca -config ca.cnf -cert root.pem -keyfile root.key -revoke revoked.pem -batch
$O ca -config ca.cnf -cert root.pem -keyfile root.key -gencrl -crldays 3000 -out root.crl -batch
rm -rf db ca.cnf ./*.key ./*.srl
