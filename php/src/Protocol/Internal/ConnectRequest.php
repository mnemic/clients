<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Internal;

use Mnemic\ErrorClass;
use Mnemic\Internal\HoldsSecret;
use Mnemic\Protocol\ClientFrames;
use Mnemic\Protocol\ErrorFrame;
use Mnemic\Protocol\Opcode;
use Mnemic\SessionParameter;

/**
 * What a Connect carries, which the core keeps until its answer, since it may go again without something its server does
 * not know.
 *
 * @property-read string $password
 *
 * @internal
 */
final readonly class ConnectRequest
{
    use HoldsSecret;

    private const string SECRET = 'password';

    /**
     * @param array<array-key, SessionParameter> $sessionParameters
     */
    public function __construct(
        public string $dbName,
        private string $user,
        #[\SensitiveParameter]
        string $password,
        /** The features asked for, a bit each. */
        public int $features,
        private array $sessionParameters,
    ) {
        $this->secret = self::hidden($password);
    }

    /** The request's opcode: any session parameter at all makes it a ConnectWithSessionParameters. */
    public function opcode(): Opcode
    {
        return $this->sessionParameters === [] ? Opcode::Connect : Opcode::ConnectWithSessionParameters;
    }

    public function body(int $requestId): string
    {
        return $this->sessionParameters === []
            ? ClientFrames::connect($requestId, $this->dbName, $this->user, $this->password, $this->features)
            : ClientFrames::connectWithSessionParameters($requestId, $this->dbName, $this->user, $this->password, $this->sessionParameters, $this->features);
    }

    /**
     * What goes in place of a Connect the server refused for what it does not know, or null when the refusal is the
     * answer. A server that predates session parameters at connect refuses their opcode, and one of the 1.0 releases
     * the features as malformed, each keeping the connection open: parameters that are all optional are left out
     * first, and then the features.
     */
    public function withoutRefused(ErrorFrame $refusal): ?self
    {
        if ($refusal->errorClass !== ErrorClass::User) {
            return null;
        }
        if ($this->sessionParameters !== []) {
            foreach ($this->sessionParameters as $parameter) {
                if (!$parameter->optional) {
                    return null;
                }
            }
            return $refusal->code === 'UNKNOWN_OPCODE' ? new self($this->dbName, $this->user, $this->password, $this->features, []) : null;
        }
        return $this->features !== 0 && $refusal->code === 'MALFORMED_REQUEST' ? new self($this->dbName, $this->user, $this->password, 0, []) : null;
    }

    /** @return array<string, mixed> */
    public function __debugInfo(): array
    {
        return ['dbName' => $this->dbName, 'user' => $this->user, 'password' => '********', 'features' => $this->features, 'sessionParameters' => $this->sessionParameters];
    }
}
