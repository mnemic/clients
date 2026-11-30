// SPDX-License-Identifier: Apache-2.0
package io.mnemic.codegen;

import io.mnemic.client.Connection;
import io.mnemic.client.ConnectionOptions;
import io.mnemic.client.Mnemic;
import io.mnemic.client.MnemicException;
import io.mnemic.client.TlsOptions;
import io.mnemic.client.internal.protocol.Text;
import io.mnemic.client.internal.transport.ConnectionUrl;
import io.mnemic.client.internal.transport.Fingerprint;
import io.mnemic.client.internal.transport.Tls;
import java.io.IOException;
import java.io.InputStream;
import java.io.PrintStream;
import java.net.URLEncoder;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.InvalidPathException;
import java.nio.file.NoSuchFileException;
import java.nio.file.Path;
import java.security.GeneralSecurityException;
import java.security.KeyStore;
import java.security.cert.CertificateException;
import java.security.cert.CertificateFactory;
import java.security.cert.X509Certificate;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.function.UnaryOperator;
import javax.net.ssl.TrustManager;
import javax.net.ssl.TrustManagerFactory;
import javax.net.ssl.X509TrustManager;
import org.jspecify.annotations.Nullable;

/**
 * The command {@code mnemic-codegen}: reads the catalog of each database it names over MQL and writes the Java file of
 * its records, or with {@code --check} reports a file the catalog no longer generates. It exits with 0 when every file
 * was written or is current; with 1 when {@code --check} found one missing or stale, a server refused or could not be
 * reached, a choice names nothing in the catalog, the catalog is one it cannot generate from
 * ({@link CodegenException}) or a file cannot be written; and with 2 for a mistaken option, which it finds before it
 * connects, by the client's own URL and fingerprint grammars and white space: a value given to a flag, and every
 * database's file and package among them. An option given is used as given, empty included; {@code MNEMIC_URL} and
 * {@code MNEMIC_TLS_FINGERPRINT} stand in only for an option left out, and are used as set, empty included, so only an
 * unset variable gives its option no value. {@code --help} prints the usage and exits with 0 once every option given
 * beside it passes those checks, an option they refuse winning over it with 2; it reads neither the options left out
 * nor the environment, so {@code --help} alone prints the usage.
 */
public final class Main {
    private Main() {}

    static final String USAGE = """
            Usage: mnemic-codegen --url <tcps://user:password@host:port/database> --out <File.java> [options]

            Options:
              --url <url>             The server and database; MNEMIC_URL when left out.
              --out <file>            The file to write, named after its class. With several --database, a path holding {database}.
              --package <name>        The file's package; by default the folders below the java folder --out lies in.
              --database <name>       A database to generate instead of the URL's; repeat for several.
              --namespace <name>      Generate the collections, enums and named types of a namespace; repeat for several.
              --collection <name>     Generate a collection, such as [Shop].[Orders]; repeat for several.
              --fingerprint <hex>     The fingerprint of a server's own certificate; MNEMIC_TLS_FINGERPRINT when left out.
              --ca-file <file>        A PEM file of certificate authorities to trust besides the platform's.
              --check                 Write nothing; exit 1 when a file is missing or differs from what the catalog generates.
              -h, --help              Show this help.

            Without --namespace and --collection, every collection outside [Mnemic] is generated.
            """;

    /**
     * Runs the command on the process's environment and exits with its code; {@link System#getenv(String)} answers
     * {@code null} for a variable that is not set and the empty string for one set but empty, which the command tells
     * apart.
     */
    public static void main(String[] args) {
        System.exit(run(List.of(args), System::getenv, System.out, System.err));
    }

    /** A mistaken option, which the command reports with its usage. */
    private static final class Usage extends Exception {
        private static final long serialVersionUID = 1L;

        Usage(String message) {
            super(message, null, false, false);
        }
    }

    /** The options a command line gives. */
    private static final class Arguments {
        @Nullable
        String url;

        @Nullable
        String out;

        @Nullable
        String packageName;

        @Nullable
        String fingerprint;

        @Nullable
        String caFile;

        boolean check;
        boolean help;
        final List<String> databases = new ArrayList<>();
        final List<String> namespaces = new ArrayList<>();
        final List<String> collections = new ArrayList<>();
    }

    private static Arguments parse(List<String> args) throws Usage {
        Arguments parsed = new Arguments();
        for (int index = 0; index < args.size(); index++) {
            String arg = args.get(index);
            String name = arg;
            String value = null;
            int equals = arg.indexOf('=');
            if (arg.startsWith("--") && equals > 0) {
                name = arg.substring(0, equals);
                value = arg.substring(equals + 1);
            }
            switch (name) {
                case "-h", "--help", "--check" -> {
                    if (value != null) {
                        throw new Usage("The option " + name + " takes no value.");
                    }
                    if (name.equals("--check")) {
                        parsed.check = true;
                    } else {
                        parsed.help = true;
                    }
                }
                case "--url",
                        "--out",
                        "--package",
                        "--fingerprint",
                        "--ca-file",
                        "--database",
                        "--namespace",
                        "--collection" -> {
                    if (value == null) {
                        if (index + 1 >= args.size()) {
                            throw new Usage("The option " + name + " needs a value.");
                        }
                        value = args.get(++index);
                    }
                    switch (name) {
                        case "--url" -> parsed.url = value;
                        case "--out" -> parsed.out = value;
                        case "--package" -> parsed.packageName = value;
                        case "--fingerprint" -> parsed.fingerprint = value;
                        case "--ca-file" -> parsed.caFile = value;
                        case "--database" -> parsed.databases.add(value);
                        case "--namespace" -> parsed.namespaces.add(value);
                        default -> parsed.collections.add(value);
                    }
                }
                default -> {
                    if (arg.startsWith("-")) {
                        throw new Usage("The option " + name + " is not one mnemic-codegen knows.");
                    }
                    throw new Usage("mnemic-codegen takes no argument '" + arg + "'.");
                }
            }
        }
        return parsed;
    }

    /**
     * The mistake of an option given empty, which is never taken for one left out; it says only that the option is
     * empty, since leaving the option out or giving it a value may each be refused in turn.
     */
    private static String empty(String option, String what) {
        return option + " is empty, which " + what + ".";
    }

    /**
     * The mistake of an empty value from its option or its variable, which is never taken for a value left out: only
     * an unset variable, every one named {@code MNEMIC_…}, leaves its option without one. A variable's offers the
     * remedy, which its caller knows the command takes.
     */
    private static String empty(String source, String what, String remedy) {
        return source.startsWith("MNEMIC_")
                ? source + " is set but empty, which " + what + ": " + remedy + "."
                : empty(source, what);
    }

    /**
     * What makes the options mistaken, decided before anything connects, or {@code null}: a URL, from {@code --url} or
     * {@code MNEMIC_URL}, that is empty or that the client's grammar refuses, a fingerprint, from {@code --fingerprint}
     * or {@code MNEMIC_TLS_FINGERPRINT}, that is empty or that the fingerprint grammar refuses, an empty
     * {@code --ca-file}, a {@code --database} or {@code --namespace} that is blank, a {@code --database} holding a lone
     * surrogate, which a URL could not carry and a percent-encoding would replace, a {@code --collection} not written
     * {@code [Namespace].[Name]}, each part bracketed, a URL bound to no database without a {@code --database}, a
     * fingerprint or authorities for a {@code tcp://} URL, whose connection no certificate secures, a fingerprint, the
     * option's or the URL's, with authorities, which the fingerprint would replace, and an option's fingerprint that
     * names another key than the URL's, those two by the client's one combination rule,
     * {@link Tls#contradiction(ConnectionUrl, byte[], boolean)}. Each names the option or the variable its value came from, and an empty
     * variable is offered only a remedy the command then takes: {@code --fingerprint} only on a {@code tcps://} URL
     * without {@code --ca-file}, where a fingerprint can be used.
     */
    private static @Nullable String mistaken(
            Arguments parsed,
            @Nullable String url,
            String urlSource,
            @Nullable String fingerprint,
            String fingerprintSource) {
        // Only --help leaves the URL out here, and then nothing that depends on the URL is checked.
        ConnectionUrl address = null;
        if (url != null) {
            if (url.isEmpty()) {
                return empty(urlSource, "is no URL", "set it to a URL, or give --url");
            }
            try {
                address = ConnectionUrl.parse(url);
            } catch (IllegalArgumentException refused) {
                return urlSource + ": " + refused.getMessage();
            }
        }
        byte[] option = null;
        if (fingerprint != null) {
            if (fingerprint.isEmpty()) {
                return empty(
                        fingerprintSource,
                        "is no fingerprint",
                        address != null && address.tls() && parsed.caFile == null
                                ? "unset it, or give --fingerprint"
                                : "unset it");
            }
            option = Fingerprint.parse(fingerprint);
            if (option == null) {
                return fingerprintSource + ": " + Fingerprint.MALFORMED;
            }
        }
        if (parsed.caFile != null && parsed.caFile.isEmpty()) {
            return empty("--ca-file", "names no file");
        }
        for (String database : parsed.databases) {
            if (Text.isBlank(database)) {
                return "--database '" + database + "' names no database: it is empty or white space alone.";
            }
            if (!StandardCharsets.UTF_8.newEncoder().canEncode(database)) {
                return "--database '" + database + "' holds a lone surrogate, which no URL's database can carry.";
            }
        }
        for (String namespace : parsed.namespaces) {
            if (Text.isBlank(namespace)) {
                return "--namespace '" + namespace + "' names no namespace: it is empty or white space alone.";
            }
        }
        for (String collection : parsed.collections) {
            List<String> parts;
            try {
                parts = Names.parts(collection);
            } catch (CodegenException refused) {
                parts = List.of();
            }
            if (parts.size() != 2) {
                return "--collection '" + collection
                        + "' is not written [Namespace].[Name], each part in brackets, as every collection is named.";
            }
        }
        if (address != null && parsed.databases.isEmpty() && address.serverLevel()) {
            return urlSource + " names no database: add one to it, or give --database.";
        }
        if (address != null && !address.tls()) {
            if (fingerprint != null) {
                return fingerprintSource + " names a certificate fingerprint, and only a tcps:// URL presents a"
                        + " certificate.";
            }
            if (parsed.caFile != null) {
                return "--ca-file names authorities, which only a tcps:// URL's certificate is checked against.";
            }
        }
        // The client's one combination rule decides; the command words it by the sources of the values.
        Tls.Contradiction contradiction = Tls.contradiction(address, option, parsed.caFile != null);
        if (contradiction == null) {
            return null;
        }
        return switch (contradiction) {
            case BESIDE_AUTHORITIES ->
                (option != null ? fingerprintSource : urlSource + "'s fingerprint")
                        + " trusts one key in place of every authority, so it takes no --ca-file.";
            case ANOTHER_KEY ->
                fingerprintSource + " names another key than the fingerprint of " + urlSource
                        + "; give the fingerprint once, or the same one in both.";
        };
    }

    /**
     * Runs the command.
     *
     * @param args the command line, without the command
     * @param environment reads an environment variable: {@code null} when it is not set, and its value, empty
     *     included, when it is
     * @return the exit code
     */
    public static int run(
            List<String> args, UnaryOperator<@Nullable String> environment, PrintStream out, PrintStream err) {
        Arguments parsed;
        try {
            parsed = parse(args);
        } catch (Usage mistaken) {
            err.print(mistaken.getMessage() + "\n\n" + USAGE);
            return 2;
        }
        // An option given is used as given, empty included; a variable stands in only for an option left out, and is
        // used as set, empty included: only an unset one, which the lookup answers with null, gives no value. --help
        // reads no variable and requires no option, so only the options given beside it are checked.
        boolean help = parsed.help;
        String url = parsed.url != null ? parsed.url : help ? null : environment.apply("MNEMIC_URL");
        String fingerprint = parsed.fingerprint != null
                ? parsed.fingerprint
                : help ? null : environment.apply("MNEMIC_TLS_FINGERPRINT");
        String outPath = parsed.out;
        if (!help && (url == null || outPath == null)) {
            err.print("Both --url (or MNEMIC_URL) and --out are required.\n\n" + USAGE);
            return 2;
        }
        if (parsed.packageName != null && !Generator.isPackage(parsed.packageName)) {
            err.print("--package '" + parsed.packageName + "' is no Java package name.\n\n" + USAGE);
            return 2;
        }
        if (outPath != null && parsed.databases.size() > 1 && !outPath.contains("{database}")) {
            err.print("With several --database, --out must hold {database}.\n\n" + USAGE);
            return 2;
        }
        String urlSource = parsed.url != null ? "--url" : "MNEMIC_URL";
        String fingerprintSource = parsed.fingerprint != null ? "--fingerprint" : "MNEMIC_TLS_FINGERPRINT";
        String mistake = mistaken(parsed, url, urlSource, fingerprint, fingerprintSource);
        if (mistake != null) {
            err.println("mnemic-codegen: " + mistake);
            return 2;
        }
        // A path the platform's file system cannot name, such as one holding a NUL, is a mistaken --ca-file, named as
        // such, as a file that cannot be read is.
        Path caFile = null;
        if (parsed.caFile != null) {
            try {
                caFile = Path.of(parsed.caFile);
            } catch (InvalidPathException refused) {
                err.println("mnemic-codegen: --ca-file names no file this system can hold: " + refused.getMessage());
                return 2;
            }
        }
        List<Target> targets = List.of();
        if (outPath != null) {
            try {
                // --help may name no URL, whose database a {database} in --out stands for when no --database is given;
                // a name every Java file and package can hold stands in for it then.
                targets = targets(
                        parsed,
                        outPath,
                        url == null ? "database" : ConnectionUrl.parse(url).database());
            } catch (Usage mistaken) {
                err.print(mistaken.getMessage() + "\n\n" + USAGE);
                return 2;
            }
        }
        ConnectionOptions options;
        try {
            // TLS options are given only when a flag names them: the client refuses TLS options given with a tcp://
            // URL, and a tcps:// URL without them trusts the platform, as the options' default does.
            ConnectionOptions.Builder connection = ConnectionOptions.builder();
            if (fingerprint != null || caFile != null) {
                TlsOptions.Builder tls = TlsOptions.builder();
                if (fingerprint != null) {
                    tls.fingerprint(fingerprint);
                }
                if (caFile != null) {
                    tls.trustCertificates(trusted(caFile));
                }
                connection.tls(tls.build());
            }
            options = connection.build();
        } catch (IllegalArgumentException | IOException | GeneralSecurityException refused) {
            err.println("mnemic-codegen: "
                    + (caFile != null && !(refused instanceof IllegalArgumentException) ? "--ca-file: " : "")
                    + refused.getMessage());
            return 2;
        }
        // Every option given passed; only --help leaves the URL out this far.
        if (help || url == null) {
            out.print(USAGE);
            return 0;
        }
        boolean stale = false;
        for (Target target : targets) {
            String database = target.database();
            Connection connection;
            try {
                connection = Mnemic.connect(database == null ? url : withDatabase(url, database), options);
            } catch (IllegalArgumentException refused) {
                err.println("mnemic-codegen: " + refused.getMessage());
                return 2;
            } catch (MnemicException failed) {
                err.println("mnemic-codegen: " + failed.getMessage());
                return 1;
            }
            try (connection) {
                Path path = target.path();
                String text = Generator.generate(Catalog.read(connection), target.choice());
                byte[] bytes = text.getBytes(StandardCharsets.UTF_8);
                boolean current = isCurrent(path, bytes);
                if (parsed.check) {
                    if (!current) {
                        err.println("mnemic-codegen: " + path
                                + " is stale: the catalog generates other code. Run mnemic-codegen without --check.");
                        stale = true;
                    }
                    continue;
                }
                if (!current) {
                    Path folder = path.toAbsolutePath().getParent();
                    if (folder != null) {
                        Files.createDirectories(folder);
                    }
                    Files.write(path, bytes);
                }
                out.println("Wrote " + path + ".");
            } catch (CodegenException | MnemicException | IOException | IllegalArgumentException failed) {
                err.println("mnemic-codegen: " + failed.getMessage());
                return 1;
            }
        }
        return stale ? 1 : 0;
    }

    /** A file the command writes: the database it reads, {@code null} for the URL's own, the file and its code. */
    private record Target(@Nullable String database, Path path, Generator.Options choice) {}

    /**
     * The file of each database the command reads, {@code --out} with {@code {database}} replaced by the database's
     * name, the URL's own when no {@code --database} is given: each a Java file named after a class, in a package
     * {@code --package} or its folders name, which every database's file is checked for before the first connection.
     */
    private static List<Target> targets(Arguments parsed, String outPath, String urlDatabase) throws Usage {
        List<@Nullable String> databases = new ArrayList<>(parsed.databases);
        if (databases.isEmpty()) {
            databases.add(null);
        }
        List<Target> targets = new ArrayList<>(databases.size());
        for (String database : databases) {
            Path path = path(outPath.replace("{database}", database == null ? urlDatabase : database));
            String className = className(path);
            String packageName = parsed.packageName != null ? parsed.packageName : packageOf(path);
            if (!Generator.isPackage(packageName)) {
                throw new Usage("--package '" + packageName + "' is no Java package name.");
            }
            targets.add(new Target(
                    database,
                    path,
                    new Generator.Options(packageName, className, parsed.namespaces, parsed.collections)));
        }
        return targets;
    }

    /** Whether a file holds exactly these bytes; a missing file does not. */
    static boolean isCurrent(Path path, byte[] bytes) throws IOException {
        try {
            return Arrays.equals(Files.readAllBytes(path), bytes);
        } catch (NoSuchFileException missing) {
            return false;
        }
    }

    /** The path {@code --out} names, which is not empty and which the platform's file system must be able to name. */
    private static Path path(String out) throws Usage {
        if (out.isEmpty()) {
            throw new Usage(empty("--out", "names no file"));
        }
        try {
            return Path.of(out);
        } catch (InvalidPathException refused) {
            throw new Usage("--out names no file this system can hold: " + refused.getMessage());
        }
    }

    /** The class a file holds, named after the file. */
    private static String className(Path path) throws Usage {
        String file = String.valueOf(path.getFileName());
        if (!file.endsWith(".java") || !Generator.isIdentifier(file.substring(0, file.length() - 5))) {
            throw new Usage("--out names " + file + ", which is no Java file named after a class.");
        }
        return file.substring(0, file.length() - 5);
    }

    /** The package of a file below a {@code java} folder of its path as given: the folders between them. */
    private static String packageOf(Path path) throws Usage {
        List<String> folders = new ArrayList<>();
        Path parent = path.normalize().getParent();
        for (Path each = parent; each != null && each.getFileName() != null; each = each.getParent()) {
            String name = String.valueOf(each.getFileName());
            if (name.equals("java")) {
                java.util.Collections.reverse(folders);
                String packageName = String.join(".", folders);
                if (!Generator.isPackage(packageName)) {
                    throw new Usage("The folders below the java folder of --out make no package name; give --package.");
                }
                return packageName;
            }
            folders.add(name);
        }
        throw new Usage("--out lies in no java folder, which would name its package; give --package.");
    }

    /**
     * The URL with another database: its path replaced by the database, percent-encoded, and its query, the
     * fingerprint that trusts the server for every database, kept.
     */
    static String withDatabase(String url, String database) {
        int authority = url.indexOf("://") < 0 ? 0 : url.indexOf("://") + 3;
        int question = url.indexOf('?', authority);
        String query = question < 0 ? "" : url.substring(question);
        String head = question < 0 ? url : url.substring(0, question);
        int path = head.indexOf('/', authority);
        String base = path < 0 ? head : head.substring(0, path);
        return base + "/" + URLEncoder.encode(database, StandardCharsets.UTF_8).replace("+", "%20") + query;
    }

    /** The authorities {@code --ca-file} has the command trust: the platform's, and the file's besides them. */
    static List<X509Certificate> trusted(Path file) throws IOException, GeneralSecurityException {
        List<X509Certificate> trusted = new ArrayList<>();
        TrustManagerFactory platform = TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm());
        platform.init((KeyStore) null);
        for (TrustManager each : platform.getTrustManagers()) {
            if (each instanceof X509TrustManager authorities) {
                trusted.addAll(Arrays.asList(authorities.getAcceptedIssuers()));
            }
        }
        trusted.addAll(certificates(file));
        return trusted;
    }

    private static List<X509Certificate> certificates(Path file) throws IOException, CertificateException {
        CertificateFactory factory = CertificateFactory.getInstance("X.509");
        List<X509Certificate> certificates = new ArrayList<>();
        try (InputStream in = Files.newInputStream(file)) {
            for (var each : factory.generateCertificates(in)) {
                certificates.add((X509Certificate) each);
            }
        }
        if (certificates.isEmpty()) {
            throw new CertificateException(file + " holds no PEM certificate.");
        }
        return certificates;
    }
}
