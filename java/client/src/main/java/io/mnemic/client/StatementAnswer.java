// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.util.Map;

/**
 * The answer to a statement, as {@link ConnectionOptions.Builder#onStatementAnswered} receives it.
 *
 * @param mql the statement's text
 * @param succeeded whether the server answered with rows or an acknowledgement, not with an error
 * @param annotations the values the server's plugins set on the answer, by name, a plugin's namespace, a dot and a name:
 *     each a {@link String}, a {@link Long} or a {@link Boolean}; empty when the answer carried none
 */
public record StatementAnswer(String mql, boolean succeeded, Map<String, Object> annotations) {}
