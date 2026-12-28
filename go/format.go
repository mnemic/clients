// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"fmt"
	"strings"
	"time"
)

// hiddenPassword stands for a password wherever a configuration is printed; one without a password prints none.
const hiddenPassword = "***"

// bareConfig is a Config without its methods, which fmt prints field by field.
type bareConfig Config

func (c Config) bare() bareConfig {
	if c.password() != "" {
		c.Password = hiddenPassword
	}
	c.secret = nil
	return bareConfig(c)
}

// Format prints the configuration for every verb of fmt with *** in place of its password, also where a struct embeds
// the Config or holds it in an exported field. fmt calls no method of a value in an unexported field, so a struct of
// your own that keeps a Config there keeps a pointer to it, which prints as an address.
func (c Config) Format(f fmt.State, verb rune) {
	formatBare(f, verb, c.bare(), "bareConfig", "Config")
}

// String is the configuration as %+v prints it, without its password.
func (c Config) String() string {
	return fmt.Sprintf("%+v", c)
}

// GoString is the configuration as %#v prints it, without its password.
func (c Config) GoString() string {
	return fmt.Sprintf("%#v", c)
}

// barePoolConfig is a PoolConfig's fields, its Config's under a name, since an embedded one would lend its methods.
type barePoolConfig struct {
	Config             bareConfig
	MaxConnections     int
	IdleTimeout        time.Duration
	AcquireTimeout     time.Duration
	DisableHealthCheck bool
	HealthCheckBypass  time.Duration
	HealthCheckTimeout time.Duration
	EvictionInterval   time.Duration
	ResetTimeout       time.Duration
	Name               string
}

// Format prints the pool's configuration for every verb of fmt with *** in place of its password.
func (c PoolConfig) Format(f fmt.State, verb rune) {
	formatBare(f, verb, barePoolConfig{
		Config: c.bare(), MaxConnections: c.MaxConnections, IdleTimeout: c.IdleTimeout, AcquireTimeout: c.AcquireTimeout,
		DisableHealthCheck: c.DisableHealthCheck, HealthCheckBypass: c.HealthCheckBypass, HealthCheckTimeout: c.HealthCheckTimeout,
		EvictionInterval: c.EvictionInterval, ResetTimeout: c.ResetTimeout, Name: c.Name,
	}, "barePoolConfig", "PoolConfig", "bareConfig", "Config")
}

// String is the pool's configuration as %+v prints it, without its password.
func (c PoolConfig) String() string {
	return fmt.Sprintf("%+v", c)
}

// GoString is the pool's configuration as %#v prints it, without its password.
func (c PoolConfig) GoString() string {
	return fmt.Sprintf("%#v", c)
}

// formatBare prints bare as f and verb ask, each type name in names, given in pairs, written as the one behind it.
func formatBare(f fmt.State, verb rune, bare any, names ...string) {
	text := fmt.Sprintf(fmt.FormatString(f, verb), bare)
	if verb == 'v' && f.Flag('#') {
		for i := 0; i < len(names); i += 2 {
			text = strings.Replace(text, "mnemic."+names[i]+"{", "mnemic."+names[i+1]+"{", 1)
		}
	}
	_, _ = f.Write([]byte(text))
}
