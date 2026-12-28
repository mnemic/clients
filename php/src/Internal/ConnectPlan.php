<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal;

use Mnemic\ConnectionOptions;
use Mnemic\ConnectionUrl;
use Mnemic\Exception\ValueException;
use Mnemic\Protocol\ClientProtocol;
use Mnemic\Protocol\Feature;
use Mnemic\SessionParameter;

/**
 * What a connection's Connect carries, decided by its URL and the options given with it, which a connection and a pool
 * ask before a socket opens.
 *
 * @property-read string $password
 *
 * @internal
 */
final readonly class ConnectPlan
{
    use HoldsSecret;

    private const string SECRET = 'password';

    /**
     * @param list<SessionParameter> $sessionParameters
     */
    private function __construct(
        public string $database,
        public ?string $user,
        #[\SensitiveParameter]
        string $password,
        public array $sessionParameters,
    ) {
        $this->secret = self::hidden($password);
    }

    /**
     * Join a URL's parts with the options', which come before them, and refuse with a `ValueException` session parameters
     * no server takes and a Connect that fits no frame.
     */
    public static function resolve(ConnectionUrl $url, ConnectionOptions $options): self
    {
        $plan = new self(
            $options->database ?? $url->database,
            $options->user ?? $url->user,
            $options->password ?? $url->password ?? '',
            self::join($url->sessionParameters, $options->sessionParameters),
        );
        (new ClientProtocol())->connect($plan->database, $plan->user ?? '', $plan->password, Feature::READ, $plan->sessionParameters);
        return $plan;
    }

    /**
     * The URL's session parameters and the options' together. A name both give must have one value and be required, as a
     * URL's parameters are, since the two would otherwise ask for different sessions.
     *
     * @param list<SessionParameter> $url
     * @param list<SessionParameter> $options
     *
     * @return list<SessionParameter>
     */
    private static function join(array $url, array $options): array
    {
        $named = [];
        foreach ($options as $parameter) {
            $named[$parameter->foldedName()] = $parameter;
        }
        foreach ($url as $parameter) {
            $given = $named[$parameter->foldedName()] ?? null;
            if ($given === null) {
                $options[] = $parameter;
            } elseif ($given->optional || $given->value !== $parameter->value) {
                throw new ValueException(\sprintf('The URL gives the session parameter "%s" and the options give it with another value or as optional: give it once.', $given->name));
            }
        }
        return SessionParameter::ordered($options);
    }

    /** @return array<string, mixed> */
    public function __debugInfo(): array
    {
        return ['database' => $this->database, 'user' => $this->user, 'password' => '********', 'sessionParameters' => $this->sessionParameters];
    }
}
