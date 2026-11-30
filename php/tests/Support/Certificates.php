<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support;

/**
 * A test authority and the certificates it issued, made once per run in a temporary directory: a server certificate
 * for 127.0.0.1 and localhost, one for another address only, and a client certificate for mutual TLS.
 */
final class Certificates
{
    private static ?self $made = null;

    private function __construct(
        public readonly string $directory,
        public readonly string $authority,
        public readonly string $server,
        public readonly string $serverKey,
        public readonly string $elsewhere,
        public readonly string $client,
        public readonly string $clientKey,
        /**
         * The server certificate's fingerprint in hexadecimal: the SHA-256 of its public key's DER
         * `SubjectPublicKeyInfo`, as OpenSSL encodes the key it parsed, which for the RSA key OpenSSL made is the
         * encoding the certificate holds; the client's own walk of the certificate is not asked.
         */
        public readonly string $serverFingerprint,
        /** The SHA-256 of the server certificate's whole DER encoding, in hexadecimal, which names no key. */
        public readonly string $serverCertificateHash,
    ) {}

    public static function get(): self
    {
        return self::$made ??= self::make();
    }

    public static function remove(): void
    {
        if (self::$made === null) {
            return;
        }
        $files = glob(self::$made->directory . '/*');
        foreach ($files === false ? [] : $files as $file) {
            unlink($file);
        }
        rmdir(self::$made->directory);
        self::$made = null;
    }

    private static function make(): self
    {
        $directory = sys_get_temp_dir() . '/mnemic-php-tls-' . bin2hex(random_bytes(4));
        mkdir($directory);
        $config = $directory . '/openssl.cnf';
        file_put_contents($config, implode("\n", [
            '[req]', 'distinguished_name = dn', '[dn]',
            '[v3_ca]', 'basicConstraints = critical, CA:TRUE', 'keyUsage = critical, keyCertSign, cRLSign',
            '[v3_server]', 'basicConstraints = CA:FALSE', 'subjectAltName = IP:127.0.0.1, DNS:localhost', 'extendedKeyUsage = serverAuth',
            '[v3_elsewhere]', 'basicConstraints = CA:FALSE', 'subjectAltName = IP:10.0.0.1', 'extendedKeyUsage = serverAuth',
            '[v3_client]', 'basicConstraints = CA:FALSE', 'extendedKeyUsage = clientAuth', '',
        ]));
        $options = ['config' => $config, 'private_key_type' => \OPENSSL_KEYTYPE_RSA, 'private_key_bits' => 2048, 'digest_alg' => 'sha256'];
        $authorityKey = self::key($options);
        $authority = self::sign(['commonName' => 'Mnemic test authority'], $authorityKey, null, $authorityKey, $options + ['x509_extensions' => 'v3_ca'], 1);
        $serverKey = self::key($options);
        $server = self::sign(['commonName' => 'mnemic-test-server'], $serverKey, $authority, $authorityKey, $options + ['x509_extensions' => 'v3_server'], 2);
        $elsewhere = self::sign(['commonName' => 'mnemic-test-elsewhere'], $serverKey, $authority, $authorityKey, $options + ['x509_extensions' => 'v3_elsewhere'], 3);
        $clientKey = self::key($options);
        $client = self::sign(['commonName' => 'mnemic-test-client'], $clientKey, $authority, $authorityKey, $options + ['x509_extensions' => 'v3_client'], 4);
        $files = [];
        foreach (['authority' => $authority, 'server' => $server, 'elsewhere' => $elsewhere, 'client' => $client] as $name => $certificate) {
            $pem = '';
            openssl_x509_export($certificate, $pem);
            $files[$name] = $directory . '/' . $name . '.pem';
            file_put_contents($files[$name], $pem);
        }
        foreach (['serverKey' => $serverKey, 'clientKey' => $clientKey] as $name => $key) {
            $pem = '';
            openssl_pkey_export($key, $pem, null, ['config' => $config]);
            $files[$name] = $directory . '/' . $name . '.pem';
            file_put_contents($files[$name], $pem);
        }
        $publicKey = openssl_pkey_get_details($serverKey);
        if (!\is_array($publicKey) || !\is_string($publicKey['key'] ?? null)) {
            throw new \RuntimeException("The test server key's public key could not be read.");
        }
        return new self(
            $directory,
            $files['authority'],
            $files['server'],
            $files['serverKey'],
            $files['elsewhere'],
            $files['client'],
            $files['clientKey'],
            hash('sha256', self::der($publicKey['key'])),
            hash('sha256', self::der((string) file_get_contents($files['server']))),
        );
    }

    /** The DER bytes of a PEM block. */
    private static function der(string $pem): string
    {
        $der = base64_decode((string) preg_replace('/-----[A-Z ]+-----|[\t\n\x0B\f\r ]+/', '', $pem), true);
        if (!\is_string($der)) {
            throw new \RuntimeException('A test PEM block holds no base64.');
        }
        return $der;
    }

    /**
     * @param array<string, mixed> $options
     */
    private static function key(array $options): \OpenSSLAsymmetricKey
    {
        $key = openssl_pkey_new($options);
        if ($key === false) {
            throw new \RuntimeException('A test key could not be made.');
        }
        return $key;
    }

    /**
     * @param array<string, string> $subject
     * @param array<string, mixed>  $options
     */
    private static function sign(array $subject, \OpenSSLAsymmetricKey $key, ?\OpenSSLCertificate $issuer, \OpenSSLAsymmetricKey $issuerKey, array $options, int $serial): \OpenSSLCertificate
    {
        $request = openssl_csr_new($subject, $key, $options);
        if (!$request instanceof \OpenSSLCertificateSigningRequest) {
            throw new \RuntimeException('A test certificate request could not be made.');
        }
        $certificate = openssl_csr_sign($request, $issuer, $issuerKey, 2, $options, $serial);
        if ($certificate === false) {
            throw new \RuntimeException('A test certificate could not be signed.');
        }
        return $certificate;
    }
}
