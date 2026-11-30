// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"context"
	"net"
	"reflect"
	"strconv"
	"testing"
	"time"
)

// TestAnAddressThatNeverAnswersHoldsTheNextOneBackForAMomentOnly holds the dial to RFC 8305's race: the next address
// starts 250 milliseconds after one that has neither connected nor failed, never once that one's share of the connect
// timeout ran out, and the attempt left behind is ended.
func TestAnAddressThatNeverAnswersHoldsTheNextOneBackForAMomentOnly(t *testing.T) {
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	port := listener.Addr().(*net.TCPAddr).Port
	silent := net.ParseIP("192.0.2.1")
	ended := make(chan struct{})
	restore := setDialSeams(
		func(context.Context, string) ([]net.IPAddr, error) {
			return []net.IPAddr{{IP: silent}, {IP: net.ParseIP("127.0.0.1")}}, nil
		},
		func(ctx context.Context, address string) (net.Conn, error) {
			if host, _, _ := net.SplitHostPort(address); host == silent.String() {
				<-ctx.Done()
				close(ended)
				return nil, ctx.Err()
			}
			var d net.Dialer
			return d.DialContext(ctx, "tcp", address)
		},
	)
	defer restore()
	cfg, err := ParseConfig("tcp://app:secret@db.example:" + strconv.Itoa(port) + "/shop")
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	started := time.Now()
	nc, err := cfg.dial(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer nc.Close()
	if took := time.Since(started); took > 2*time.Second {
		t.Fatalf("the answering address waited %v", took)
	}
	select {
	case <-ended:
	case <-time.After(2 * time.Second):
		t.Fatal("the attempt that never answered was not ended")
	}
}

// closeRecorder is a connection that says when it was closed.
type closeRecorder struct {
	net.Conn
	closed chan struct{}
}

func (c *closeRecorder) Close() error {
	select {
	case <-c.closed:
	default:
		close(c.closed)
	}
	return c.Conn.Close()
}

// TestAnAttemptThatConnectsAsTheRaceEndsIsClosed holds the race to closing every connection it does not keep: an attempt
// that connects as the dial's context ends, after the dial gave up on it, is closed all the same, never left open.
func TestAnAttemptThatConnectsAsTheRaceEndsIsClosed(t *testing.T) {
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	port := listener.Addr().(*net.TCPAddr).Port
	late := &closeRecorder{closed: make(chan struct{})}
	restore := setDialSeams(
		func(context.Context, string) ([]net.IPAddr, error) {
			return []net.IPAddr{{IP: net.ParseIP("127.0.0.1")}}, nil
		},
		func(ctx context.Context, address string) (net.Conn, error) {
			var d net.Dialer
			nc, err := d.Dial("tcp", address)
			if err != nil {
				return nil, err
			}
			// The connection is made, and handed over only once the dial has given up on it.
			<-ctx.Done()
			late.Conn = nc
			return late, nil
		},
	)
	defer restore()
	cfg, err := ParseConfig("tcp://app:secret@db.example:" + strconv.Itoa(port) + "/shop")
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 300*time.Millisecond)
	defer cancel()
	if nc, err := cfg.dial(ctx); err == nil {
		nc.Close()
		t.Fatal("the dial kept a connection its context had ended for")
	}
	select {
	case <-late.closed:
	case <-time.After(2 * time.Second):
		t.Fatal("the connection made as the race ended was left open")
	}
}

// TestTheFamiliesAreInterleavedInTheFirstFamilysOrder holds the order addresses are tried in to RFC 8305 section 4.
func TestTheFamiliesAreInterleavedInTheFirstFamilysOrder(t *testing.T) {
	ip := func(text string) net.IPAddr { return net.IPAddr{IP: net.ParseIP(text)} }
	six1, six2, four1, four2 := ip("::1"), ip("fe80::1"), ip("127.0.0.1"), ip("127.0.0.2")
	if got := interleave([]net.IPAddr{six1, six2, four1, four2}); !reflect.DeepEqual(got, []net.IPAddr{six1, four1, six2, four2}) {
		t.Fatalf("got %v", got)
	}
	if got := interleave([]net.IPAddr{four1, four2, six1}); !reflect.DeepEqual(got, []net.IPAddr{four1, six1, four2}) {
		t.Fatalf("got %v", got)
	}
}
