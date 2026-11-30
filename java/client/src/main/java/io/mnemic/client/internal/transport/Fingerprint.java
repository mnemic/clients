// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.transport;

import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.security.cert.CertificateParsingException;
import java.util.HexFormat;
import org.jspecify.annotations.Nullable;

/**
 * A certificate fingerprint, the one way the client names the key a server presents: the SHA-256 of the DER bytes of
 * the certificate's {@code tbsCertificate.subjectPublicKeyInfo} exactly as the certificate encodes them, the SPKI
 * fingerprint of C. Evans, C. Palmer and R. Sleevi, RFC 7469, 2015, section 2.4 (see the Java client's decision,
 * References). It names the key rather than one certificate, so a server's renewal over the same key keeps it, as an
 * SSH host key does. The bytes are cut out of the certificate's own encoding by walking its DER (RFC 5280, section
 * 4.1), never taken from {@code getPublicKey().getEncoded()}, which re-encodes the key the JDK parsed: an RSA key
 * whose AlgorithmIdentifier omits its NULL comes back with one, and a curve given by explicit parameters is not parsed
 * at all.
 *
 * <p>Its text, which the server's startup log prints, {@code TlsOptions.Builder.fingerprint} takes and a connection
 * URL's {@code fingerprint} parameter carries, is 64 hexadecimal digits in either case with an optional {@code :}
 * between two pairs; its canonical text is the 64 digits in upper case.
 */
public final class Fingerprint {
    /** The bytes of a fingerprint, a SHA-256. */
    public static final int LENGTH = 32;

    /** The refusal of a text that is no fingerprint. */
    public static final String MALFORMED =
            "A certificate fingerprint is 64 hexadecimal digits in either case, with an optional ':' between two pairs"
                    + " of them.";

    /** The identifier octet of a SEQUENCE. */
    private static final int SEQUENCE = 0x30;

    /** The identifier octet of an INTEGER, a certificate's serial number. */
    private static final int INTEGER = 0x02;

    /** The identifier octet of {@code [0] EXPLICIT}, a certificate's version. */
    private static final int VERSION = 0xA0;

    /** The low bits of an identifier octet that say a tag number follows in octets of its own. */
    private static final int HIGH_TAG_NUMBER = 0x1F;

    private Fingerprint() {}

    /**
     * The fingerprint a text names, or {@code null} for any other text: 64 ASCII hexadecimal digits in either case,
     * with an optional {@code :} between two pairs and nothing else, so an empty text, a space, a leading, trailing or
     * doubled {@code :} and a {@code :} inside a pair are refused.
     */
    public static byte @Nullable [] parse(String text) {
        byte[] fingerprint = new byte[LENGTH];
        int written = 0;
        int index = 0;
        while (index < text.length()) {
            if (written == LENGTH || index + 1 >= text.length()) {
                return null;
            }
            int high = hex(text.charAt(index));
            int low = hex(text.charAt(index + 1));
            if (high < 0 || low < 0) {
                return null;
            }
            fingerprint[written++] = (byte) (high << 4 | low);
            index += 2;
            if (index < text.length() && text.charAt(index) == ':') {
                index++;
                if (index == text.length()) {
                    return null;
                }
            }
        }
        return written == LENGTH ? fingerprint : null;
    }

    /** The value of an ASCII hexadecimal digit, or -1 for any other character, a digit of another script included. */
    private static int hex(char character) {
        if (character >= '0' && character <= '9') {
            return character - '0';
        }
        if (character >= 'a' && character <= 'f') {
            return character - 'a' + 10;
        }
        if (character >= 'A' && character <= 'F') {
            return character - 'A' + 10;
        }
        return -1;
    }

    /** The canonical text of a fingerprint: its 64 digits in upper case. */
    public static String text(byte[] fingerprint) {
        return HexFormat.of().withUpperCase().formatHex(fingerprint);
    }

    /**
     * The fingerprint of a DER certificate, the SHA-256 of the {@code subjectPublicKeyInfo} bytes it holds.
     *
     * @throws CertificateParsingException for bytes that are not one DER certificate whose
     *     {@code subjectPublicKeyInfo} can be found, trailing bytes included
     */
    public static byte[] of(byte[] certificate) throws CertificateParsingException {
        Element key = subjectPublicKeyInfo(certificate);
        MessageDigest sha256;
        try {
            sha256 = MessageDigest.getInstance("SHA-256");
        } catch (NoSuchAlgorithmException impossible) {
            throw new CertificateParsingException(impossible);
        }
        sha256.update(certificate, key.start(), key.end() - key.start());
        return sha256.digest();
    }

    /**
     * The {@code subjectPublicKeyInfo} of a DER certificate, as the certificate encodes it: the element of its
     * {@code tbsCertificate} after the optional {@code [0]} version, the serial number, the signature algorithm, the
     * issuer, the validity and the subject. The walk reads each element's identifier and length and skips its content,
     * so it reads nothing of a key, a name or an extension it does not need.
     */
    private static Element subjectPublicKeyInfo(byte[] certificate) throws CertificateParsingException {
        Element whole = read(certificate, 0, certificate.length);
        if (whole.tag() != SEQUENCE || whole.end() != certificate.length) {
            throw refused("it is no one DER SEQUENCE");
        }
        Element tbs = read(certificate, whole.content(), whole.end());
        if (tbs.tag() != SEQUENCE) {
            throw refused("its tbsCertificate is no SEQUENCE");
        }
        Element element = read(certificate, tbs.content(), tbs.end());
        if (element.tag() == VERSION) {
            element = read(certificate, element.end(), tbs.end());
        }
        if (element.tag() != INTEGER) {
            throw refused("its tbsCertificate opens with neither a version nor a serial number");
        }
        // The signature algorithm, the issuer, the validity and the subject, each a SEQUENCE.
        for (int skipped = 0; skipped < 4; skipped++) {
            element = read(certificate, element.end(), tbs.end());
            if (element.tag() != SEQUENCE) {
                throw refused("its tbsCertificate lacks one of the SEQUENCEs before its subjectPublicKeyInfo");
            }
        }
        Element key = read(certificate, element.end(), tbs.end());
        if (key.tag() != SEQUENCE) {
            throw refused("its subjectPublicKeyInfo is no SEQUENCE");
        }
        return key;
    }

    /**
     * A DER element: where it starts, its identifier octet, where its content starts and where it ends.
     *
     * @param start the offset of its identifier octet
     * @param tag its identifier octet
     * @param content the offset of its content
     * @param end the offset after its content
     */
    private record Element(int start, int tag, int content, int end) {}

    /**
     * The element at an offset that must end by a bound: one identifier octet of a tag number below 31, as every
     * element the walk reads has, and a definite length in its shortest form, of at most four octets, as DER requires
     * (ITU-T X.690, section 10.1).
     */
    private static Element read(byte[] der, int start, int bound) throws CertificateParsingException {
        if (start + 1 >= bound) {
            throw refused("an element is cut short");
        }
        int tag = der[start] & 0xFF;
        if ((tag & HIGH_TAG_NUMBER) == HIGH_TAG_NUMBER) {
            throw refused("an element has a tag number of more than one octet");
        }
        int first = der[start + 1] & 0xFF;
        int content = start + 2;
        long length = first;
        if (first >= 0x80) {
            int octets = first & 0x7F;
            if (octets == 0) {
                throw refused("an element has an indefinite length, which DER does not allow");
            }
            if (octets > 4 || content + octets > bound) {
                throw refused("an element's length is longer than four octets or cut short");
            }
            if (der[content] == 0) {
                throw refused("an element's length has a leading zero octet, which DER does not allow");
            }
            length = 0;
            for (int octet = 0; octet < octets; octet++) {
                length = length << 8 | (der[content + octet] & 0xFF);
            }
            if (length < 0x80) {
                throw refused("an element's length under 128 is written in the long form, which DER does not allow");
            }
            content += octets;
        }
        if (length > bound - content) {
            throw refused("an element runs past the one that holds it");
        }
        return new Element(start, tag, content, content + (int) length);
    }

    private static CertificateParsingException refused(String reason) {
        return new CertificateParsingException(
                "The server's certificate is no DER X.509 certificate whose key can be found: " + reason + ".");
    }
}
