<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Models;

/** A hand-written enum of GUID values, each member's value its canonical text. */
enum Kind: string
{
    case Card = '550e8400-e29b-41d4-a716-446655440000';
    case Invoice = '6ba7b810-9dad-11d1-80b4-00c04fd430c8';
}
