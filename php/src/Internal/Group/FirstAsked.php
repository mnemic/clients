<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

use Mnemic\ServerAddress;
use Mnemic\ServerMemory;

/**
 * Which of the addresses given this process asks first, by what the one before left, and what it leaves for the next.
 * What another wrote to the memory can change that order and nothing else.
 *
 * @internal
 */
final class FirstAsked
{
    private readonly string $key;
    private ?string $recalled = null;
    private bool $served = false;

    /**
     * @param non-empty-list<ServerAddress> $given
     */
    public function __construct(
        private readonly ServerMemory $memory,
        private readonly array $given,
        bool $tls,
        Reads $reads,
    ) {
        // Neither the user nor the password is in it.
        $servers = implode(',', array_map(static fn(ServerAddress $address): string => $address->key(), $given));
        $this->key = 'mnemic.' . substr(hash('sha256', ($tls ? 'tcps ' : 'tcp ') . $reads->value . ' ' . $servers), 0, 32);
    }

    /** The address the process before left word of, or null when nobody did. */
    public function address(): ?ServerAddress
    {
        try {
            $this->recalled = $this->memory->recall($this->key);
        } catch (\Throwable) {
            return null;
        }
        return array_values(array_filter($this->given, fn(ServerAddress $address): bool => $address->key() === $this->recalled))[0] ?? null;
    }

    /** A server served the first call of this process. Where it answered at none of the addresses given, one that named it did. */
    public function served(KnownServer $server, Knowledge $known): void
    {
        if ($this->served) {
            return;
        }
        $this->served = true;
        foreach ([$server, ...$known->servers] as $one) {
            foreach ($one->addresses as $address) {
                if ($address->given && $address->answeredForGroup) {
                    $this->remember($address->key);
                    return;
                }
            }
        }
    }

    /**
     * No server answered in the time of a call. One that keeps a connection open and says nothing may have had all of it, so
     * the next process begins at an address this one did not come to ask.
     */
    public function failed(Knowledge $known): void
    {
        foreach ($known->servers as $server) {
            if ($server->checkBegan === null) {
                foreach ($server->addresses as $address) {
                    if ($address->given) {
                        $this->remember($address->key);
                        return;
                    }
                }
            }
        }
    }

    private function remember(string $address): void
    {
        if ($address === $this->recalled) {
            return;
        }
        $this->recalled = $address;
        try {
            $this->memory->remember($this->key, $address);
        } catch (\Throwable) {
            // The next process then asks in the order given.
        }
    }
}
