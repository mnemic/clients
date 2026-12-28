<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

/**
 * What the client does after an attempt that did not succeed.
 *
 * @internal
 */
enum Next: string
{
    /** It fails with the error that ended the attempt. */
    case Fail = 'fail';
    /** It is sent, or its function runs, again as the next attempt. */
    case Again = 'again';
    /** It is sent again, and the attempt that never reached a server counts as none. */
    case Uncounted = 'uncounted';
    /** It is sent once more to the server that takes writes, whose answer is final. */
    case OnWritable = 'onWritable';
    /** It fails with the error that says its outcome is unknown. */
    case Unknown = 'unknown';
    /** The client asks what became of the transaction. */
    case Settle = 'settle';

    /** Whether another attempt follows. */
    public function isAnother(): bool
    {
        return $this === self::Again || $this === self::Uncounted || $this === self::OnWritable;
    }
}
