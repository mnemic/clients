// SPDX-License-Identifier: Apache-2.0

package mnemic_test

import (
	"bytes"
	"fmt"
	"log/slog"
	"strings"
	"testing"

	mnemic "mnemic.io/go"
	"mnemic.io/go/protocol"
)

const secret = "s3cr3t-pa55"

// TestAConfigNeverPrintsItsPassword formats a Config, and what embeds or holds one, with every verb that prints a
// struct: the password never shows, and the settings beside it do.
func TestAConfigNeverPrintsItsPassword(t *testing.T) {
	cfg, err := mnemic.ParsePoolConfig("tcp://app:" + secret + "@db.example.com:6000/shop?set.app.tenant=acme")
	if err != nil {
		t.Fatal(err)
	}
	cfg.MaxConnections = 7
	pool, err := mnemic.NewPoolConfig(cfg)
	if err != nil {
		t.Fatal(err)
	}
	defer pool.Close()
	type embeds struct {
		mnemic.Config
		Extra string
	}
	type holds struct {
		Database mnemic.PoolConfig
		More     *mnemic.Config
	}
	connect := protocol.ConnectRequest{Database: "shop", User: "app", Password: secret}
	values := map[string]any{
		"Config": cfg.Config, "*Config": &cfg.Config, "PoolConfig": *cfg, "*PoolConfig": cfg,
		"a struct that embeds a Config": embeds{Config: cfg.Config}, "a struct that holds a PoolConfig": holds{*cfg, &cfg.Config},
		"[]Config": []mnemic.Config{cfg.Config}, "ConnectRequest": connect, "*ConnectRequest": &connect, "*Pool": pool,
	}
	for name, value := range values {
		for _, verb := range []string{"%v", "%+v", "%#v", "%s", "%q", "%x", "%X", "%d"} {
			text := fmt.Sprintf(verb, value)
			if strings.Contains(text, secret) || strings.Contains(strings.ToLower(text), fmt.Sprintf("%x", secret)) {
				t.Errorf("%s of a %s prints the password: %s", verb, name, text)
			}
		}
		if stringer, ok := value.(fmt.Stringer); ok && strings.Contains(stringer.String(), secret) {
			t.Errorf("String of a %s prints the password", name)
		}
		if stringer, ok := value.(fmt.GoStringer); ok && strings.Contains(stringer.GoString(), secret) {
			t.Errorf("GoString of a %s prints the password", name)
		}
		var log bytes.Buffer
		slog.New(slog.NewTextHandler(&log, nil)).Info("connecting", "to", value)
		slog.New(slog.NewJSONHandler(&log, nil)).Info("connecting", "to", value)
		if strings.Contains(log.String(), secret) {
			t.Errorf("a log line of a %s holds the password: %s", name, log.String())
		}
	}
	for text, wants := range map[string][]string{
		fmt.Sprintf("%+v", cfg.Config): {"Host:db.example.com", "Port:6000", "User:app", "Password:***", "app.tenant"},
		fmt.Sprintf("%+v", cfg):        {"Host:db.example.com", "Password:***", "MaxConnections:7"},
		fmt.Sprintf("%#v", cfg.Config): {"mnemic.Config{", `Host:"db.example.com"`, `Password:"***"`},
		fmt.Sprintf("%#v", *cfg):       {"mnemic.PoolConfig{", "MaxConnections:7", `Password:"***"`},
		cfg.String():                   {"Password:***", "MaxConnections:7"},
		fmt.Sprintf("%+v", connect):    {"User:app", "Password:***"},
	} {
		for _, want := range wants {
			if !strings.Contains(text, want) {
				t.Errorf("%q is missing %q", text, want)
			}
		}
	}
	if text := fmt.Sprintf("%+v", mnemic.Config{Host: "h"}); strings.Contains(text, "***") {
		t.Errorf("a Config without a password prints one: %s", text)
	}
	if cfg.Password != secret {
		t.Error("formatting changed the Config")
	}
}

// TestAConnectionNeverPrintsThePassword formats a connection, whose fields hold its configuration.
func TestAConnectionNeverPrintsThePassword(t *testing.T) {
	e := newEngine(t)
	cfg := e.config()
	cfg.Password = secret
	c, err := mnemic.ConnectConfig(t.Context(), cfg)
	if err != nil {
		t.Fatal(err)
	}
	// Printed once closed, when no goroutine of the connection changes what is read.
	_ = c.Close()
	for _, verb := range []string{"%v", "%+v", "%#v", "%s", "%x"} {
		if text := fmt.Sprintf(verb, c); strings.Contains(text, secret) {
			t.Errorf("%s of a Conn prints the password: %s", verb, text)
		}
	}
}

// TestARefusedURLNamesNoSecret refuses URLs whose password was not percent-encoded, so that a part of it lands where the
// grammar reads something else.
func TestARefusedURLNamesNoSecret(t *testing.T) {
	for _, url := range []string{
		"tcps://app:hunter2/x@db.example.com", "tcps://app:hunter2?x@db.example.com", "tcps://app:hunter2#x@db.example.com",
		"tcps://app:%zzhunter2@db.example.com", "tcps://app:x@hunter2@db.example.com", "tcps://:hunter2@db.example.com",
		"tcps://app:hunter2,x/y@db.example.com", "tcps://app:x,hunter2/y@db.example.com", "tcps://app:x,[hunter2]/y@db.example.com",
		"tcps://app:1,hunter[2/y@db.example.com",
	} {
		_, err := mnemic.ParseConfig(url)
		if err == nil {
			t.Errorf("%s is accepted", url)
		} else if strings.Contains(err.Error(), "hunter") {
			t.Errorf("%s is refused with a part of its password: %v", url, err)
		}
	}
}
