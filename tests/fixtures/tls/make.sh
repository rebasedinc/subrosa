set -e
O=${OPENSSL:-openssl} # 3.4 or later, for -not_before
leaf() { # name subject-alt-name not-before not-after issuer-cert issuer-key
  printf 'subjectAltName=%s\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\n' "$2" > ext.cnf
  $O req -new -key leaf.key -subj "/CN=$1" -out leaf.csr
  $O x509 -req -in leaf.csr -CA "$5" -CAkey "$6" -set_serial "0x$(printf %s "$1" | $O dgst -sha256 -r | cut -c1-16)" \
    -not_before "$3" -not_after "$4" -extfile ext.cnf -sha256 -out "$1.pem"
  rm -f leaf.csr ext.cnf
}
root() { # name
  $O genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out "$1.key"
  printf 'basicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\nsubjectKeyIdentifier=hash\n' > ca.cnf
  $O req -new -key "$1.key" -subj "/CN=ts test $1" -out ca.csr
  $O x509 -req -in ca.csr -signkey "$1.key" -not_before 20260101000000Z -not_after 21260101000000Z -extfile ca.cnf -sha256 -out "$1.pem"
  rm -f ca.csr ca.cnf
}
root ca
root stranger-ca
$O genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out leaf.key
leaf localhost DNS:localhost 20260101000000Z 21260101000000Z ca.pem ca.key
leaf expired DNS:localhost 20200101000000Z 20210101000000Z ca.pem ca.key
leaf other-host DNS:other.test 20260101000000Z 21260101000000Z ca.pem ca.key
leaf stranger DNS:localhost 20260101000000Z 21260101000000Z stranger-ca.pem stranger-ca.key
# macOS refuses a leaf of more than 398 days before it checks the root.
leaf brief DNS:localhost 20261001000000Z 20271001000000Z ca.pem ca.key
rm -f stranger-ca.key ca.key ca.srl stranger-ca.srl
# A leaf with one bit of its signature flipped: the last byte of the DER is in the signature value.
$O x509 -in localhost.pem -outform DER -out localhost.der
python3 -I -c "import sys;b=bytearray(open('localhost.der','rb').read());b[-1]^=1;open('tampered.der','wb').write(b)"
$O x509 -in tampered.der -inform DER -out tampered.pem 2>/dev/null || python3 -I -c "
import base64;b=open('tampered.der','rb').read();e=base64.encodebytes(b).decode().replace('\n','');print('-----BEGIN CERTIFICATE-----');[print(e[i:i+64]) for i in range(0,len(e),64)];print('-----END CERTIFICATE-----')" > tampered.pem
rm -f localhost.der tampered.der
