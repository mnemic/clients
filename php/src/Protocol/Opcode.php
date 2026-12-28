<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

/**
 * The opcode byte of each frame, named as the framing page names the frames.
 */
enum Opcode: int
{
    case Connect = 0x60;
    case ResetSession = 0x61;
    case CancelRequest = 0x62;
    case ConnectWithSessionParameters = 0x63;
    case Ping = 0x70;
    case ExecuteMql = 0xA0;
    case Pong = 0x71;
    case ChangeNotification = 0x72;
    case SchemaChanged = 0x73;
    case PluginNotification = 0x74;
    case SessionTerminated = 0x75;
    case SubscriptionEnded = 0x76;
    case SessionEnded = 0x77;
    case ServerGroup = 0x78;
    case Ok = 0x80;
    case Error = 0x81;
    case ResultEnd = 0xA2;
    case MqlOk = 0xA3;
    case Row = 0xA4;
    case ResultSchema = 0xA5;
    case StatementAnnotations = 0xA6;

    /** Whether a server sends frames of this opcode; a frame of any other opcode from a server is malformed. */
    public function isServerOpcode(): bool
    {
        return match ($this) {
            self::Connect, self::ConnectWithSessionParameters, self::ResetSession, self::CancelRequest, self::Ping, self::ExecuteMql => false,
            default => true,
        };
    }

    /** Whether a frame of this opcode answers a request, routed by the request identifier of its first four bytes. */
    public function isCorrelated(): bool
    {
        return match ($this) {
            self::Ok, self::Error, self::ResultSchema, self::Row, self::ResultEnd, self::MqlOk, self::StatementAnnotations => true,
            default => false,
        };
    }
}
