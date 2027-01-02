// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"context"
	"errors"
	"io"
	"iter"
	"sync"
	"time"

	"mnemic.io/go/protocol"
)

// Key is a document's primary key in a change notification, with its type.
type Key = protocol.Key

// ChangeType is the kind of change a change notification reports, such as Insert.
type ChangeType = protocol.ChangeType

// The change types, by their exact names.
const (
	ChangeInsert           = protocol.ChangeInsert
	ChangeUpdate           = protocol.ChangeUpdate
	ChangeDelete           = protocol.ChangeDelete
	ChangeTemporalEnd      = protocol.ChangeTemporalEnd
	ChangeInsertVersion    = protocol.ChangeInsertVersion
	ChangeVersionActivated = protocol.ChangeVersionActivated
	ChangeVersionExpired   = protocol.ChangeVersionExpired
	ChangeSeal             = protocol.ChangeSeal
	ChangeUnseal           = protocol.ChangeUnseal
)

// Notification is one push a subscription received (push.md). A change or dependency subscription's notification
// names the changed document's collection and key, the kind of change and the commit's instant, never the document;
// a dependency subscription's also names the referenced document whose change reached it. A plugin subscription's
// carries the plugin, the channel and the payload.
type Notification struct {
	// Kind is the subscription's kind: change, dependency or plugin.
	Kind           SubscriptionKind
	SubscriptionID string

	// Collection is the changed document's collection, as the catalog names it, such as [Shop].[Orders].
	Collection string
	Key        Key
	ChangeType ChangeType
	// Time is the commit's instant, or the temporal boundary's, in UTC.
	Time time.Time
	// SourceCollection and SourceKey name a dependency notification's referenced document.
	SourceCollection string
	SourceKey        Key

	// PluginID, Channel and Payload carry a plugin's event.
	PluginID UUID
	Channel  string
	Payload  []byte
}

func changeNotification(f protocol.ChangeNotification) Notification {
	n := Notification{Kind: protocol.SubscriptionChange, SubscriptionID: f.SubscriptionID, Collection: f.Collection, Key: f.Key, ChangeType: f.ChangeType, Time: f.Time()}
	if f.HasSource {
		n.Kind, n.SourceCollection, n.SourceKey = protocol.SubscriptionDependency, f.SourceCollection, f.SourceKey
	}
	return n
}

func pluginNotification(f protocol.PluginNotification) Notification {
	return Notification{Kind: protocol.SubscriptionPlugin, SubscriptionID: f.SubscriptionID, PluginID: f.PluginID, Channel: f.Channel, Payload: f.Payload}
}

type subscriptionState uint8

const (
	subscriptionOpen subscriptionState = iota
	subscriptionStopping
	subscriptionEnded
)

// Subscription is one subscription's notifications, in the order the server sent them (conventions.md#subscriptions).
// It ends in one of three ways. The application ends it, with Close, a reset, a rebinding Connect, closing the
// connection or giving back the lease that holds it: it ends without an error, and notifications not read yet are
// dropped. The server ends it with SubscriptionEnded: the notifications that arrived before are read, and then its
// *Error. The connection fails: the notifications that arrived before are read, and then the failure. Nothing
// subscribes again on its own. Notifications wait unread up to Config.SubscriptionBuffer, and then the connection stops
// reading, its other answers with it, until the application reads.
type Subscription struct {
	c *Conn
	// via is the lease the subscription was made through, nil for none: once it is released, which ended the
	// subscription, Close sends no UNSUBSCRIBE on its connection, which may already be the next holder's.
	via    *Lease
	id     string
	kind   SubscriptionKind
	bound  int
	mu     sync.Mutex
	queue  []Notification
	state  subscriptionState
	err    error
	signal chan struct{}
	space  chan struct{}
	done   chan struct{}
	onEnd  []func()
	closer sync.Mutex
}

func newSubscription(c *Conn, id string, kind SubscriptionKind, bound int) *Subscription {
	return &Subscription{c: c, id: id, kind: kind, bound: bound, signal: make(chan struct{}, 1), space: make(chan struct{}, 1), done: make(chan struct{})}
}

// ID is the identifier the server named the subscription by, which UNSUBSCRIBE names.
func (s *Subscription) ID() string { return s.id }

// Kind is which pushes the subscription receives, as its MqlOk named it.
func (s *Subscription) Kind() SubscriptionKind { return s.kind }

// Done is closed once the subscription ended, whichever way.
func (s *Subscription) Done() <-chan struct{} { return s.done }

// Err is the server's error or the connection's failure that ended the subscription, once Done is closed; nil when the
// application ended it.
func (s *Subscription) Err() error {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.err
}

// deliver queues a routed push, waiting while the queue is at its bound: a full queue stops the connection reading,
// except while a request on the connection awaits its answer, which the notifications would hold up; the server's
// own bound on unread pushes protects the connection meanwhile (conventions.md#subscriptions).
func (s *Subscription) deliver(n Notification) {
	s.mu.Lock()
	for s.state == subscriptionOpen && len(s.queue) >= s.bound {
		s.mu.Unlock()
		if s.c.busy() {
			s.mu.Lock()
			break
		}
		select {
		case <-s.space:
		case <-s.c.requested:
		case <-s.done:
			return
		case <-s.c.done:
			return
		}
		s.mu.Lock()
	}
	if s.state == subscriptionOpen {
		s.queue = append(s.queue, n)
	}
	s.mu.Unlock()
	notify(s.signal)
}

// end ends the subscription: quietly, dropping what is unread, when err is nil or the application was ending it;
// after the unread notifications with err otherwise.
func (s *Subscription) end(err error) {
	s.mu.Lock()
	if s.state == subscriptionEnded {
		s.mu.Unlock()
		return
	}
	stopping := s.state == subscriptionStopping
	s.state = subscriptionEnded
	if err == nil || stopping {
		s.queue = nil
	} else {
		s.err = err
	}
	hooks := s.onEnd
	s.onEnd = nil
	close(s.done)
	s.mu.Unlock()
	notify(s.signal)
	for _, hook := range hooks {
		hook()
	}
}

// whenEnded runs hook once the subscription ended, at once when it already has.
func (s *Subscription) whenEnded(hook func()) {
	s.mu.Lock()
	if s.state != subscriptionEnded {
		s.onEnd = append(s.onEnd, hook)
		s.mu.Unlock()
		return
	}
	s.mu.Unlock()
	hook()
}

// Next waits for the next notification. At the end it returns io.EOF when the application ended the subscription,
// and otherwise the server's error or the connection's failure, after every notification that arrived before it;
// when ctx ends first it returns ctx's cause and the subscription stays open.
func (s *Subscription) Next(ctx context.Context) (Notification, error) {
	for {
		s.mu.Lock()
		if len(s.queue) > 0 {
			n := s.queue[0]
			s.queue[0] = Notification{}
			s.queue = s.queue[1:]
			s.mu.Unlock()
			notify(s.space)
			return n, nil
		}
		if s.state == subscriptionEnded {
			err := s.err
			s.mu.Unlock()
			if err == nil {
				return Notification{}, io.EOF
			}
			return Notification{}, err
		}
		s.mu.Unlock()
		select {
		case <-s.signal:
		case <-ctx.Done():
			return Notification{}, context.Cause(ctx)
		}
	}
}

// All yields every notification until the subscription ends, and then the server's error or the connection's failure
// if one ended it. Leaving the loop early, or ctx ending, closes the subscription.
func (s *Subscription) All(ctx context.Context) iter.Seq2[Notification, error] {
	return func(yield func(Notification, error) bool) {
		for {
			n, err := s.Next(ctx)
			if errors.Is(err, io.EOF) {
				return
			}
			if err != nil {
				ended := s.ended()
				if !ended {
					s.closeWithin(ctx)
				}
				yield(Notification{}, err)
				return
			}
			if !yield(n, nil) {
				s.closeWithin(ctx)
				return
			}
		}
	}
}

func (s *Subscription) ended() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.state == subscriptionEnded
}

// closeWithin closes the subscription for a loop that left it, even when the loop's context ended.
func (s *Subscription) closeWithin(ctx context.Context) {
	closing, cancel := context.WithTimeout(context.WithoutCancel(ctx), s.c.cfg.cancelGrace())
	defer cancel()
	_ = s.Close(closing)
}

// Close ends the subscription with UNSUBSCRIBE: delivery stops at once, notifications not read yet are dropped, and
// Close returns once the server answered. A Close that fails can be called again; Close of a subscription that already
// ended sends nothing and returns nil.
func (s *Subscription) Close(ctx context.Context) error {
	s.closer.Lock()
	defer s.closer.Unlock()
	s.mu.Lock()
	switch s.state {
	case subscriptionEnded:
		s.mu.Unlock()
		return nil
	case subscriptionOpen:
		s.state = subscriptionStopping
		s.queue = nil
	}
	s.mu.Unlock()
	notify(s.space)
	notify(s.signal)
	_, _, err := s.c.exec(ctx, "UNSUBSCRIBE @id", []any{Named("id", s.id)}, s.via, false)
	if errors.Is(err, ErrLeaseReleased) {
		// The lease's release ended the subscription with the session; the connection is no longer the lease's.
		s.end(nil)
		return nil
	}
	var server *Error
	if err != nil && !(errors.As(err, &server) && server.Code == "UNKNOWN_OBJECT") {
		// A subscription the server, the session or the connection's end already released is over.
		if s.ended() {
			return nil
		}
		return err
	}
	s.c.mu.Lock()
	s.c.core.ReleaseSubscription(s.id)
	s.c.mu.Unlock()
	s.c.forgetSubscription(s.id)
	s.end(nil)
	return nil
}

// subscribeRefusal is why Subscribe refuses a statement before it is sent, nil for one whose first word, past comments
// and the white space MQL skips, U+0020 and U+0009 to U+000D alone, is SUBSCRIBE in some case, as the lexer reads
// keywords (conventions.md#a-statements-first-word): a statement that begins with any other white space, such as
// U+00A0 or U+3000, begins with no word and is refused, as the server would refuse it.
func subscribeRefusal(mql string) error {
	if protocol.SameName(leadingWord(mql), "SUBSCRIBE") {
		return nil
	}
	return errors.New("mnemic: Subscribe runs a SUBSCRIBE statement; run any other statement with Exec")
}

// Subscribe runs a SUBSCRIBE statement and returns the subscription its MqlOk names; it refuses before sending it any
// statement whose first word, past comments and the white space MQL skips, is not SUBSCRIBE in some case, as the
// lexer reads keywords (conventions.md#a-statements-first-word). The subscription belongs to the connection's session: a reset, a rebinding Connect or closing the
// connection ends it. A SUBSCRIBE whose ctx ended but which the server answered all the same is ended with UNSUBSCRIBE
// before Subscribe returns the cancellation.
func (c *Conn) Subscribe(ctx context.Context, mql string, args ...any) (*Subscription, error) {
	sub, _, err := c.subscribe(ctx, mql, args, nil)
	return sub, err
}

// subscribe is Subscribe, made through the lease via when it is not nil, which the subscription keeps for its
// UNSUBSCRIBE.
func (c *Conn) subscribe(ctx context.Context, mql string, args []any, via *Lease) (*Subscription, *request, error) {
	if err := subscribeRefusal(mql); err != nil {
		return nil, nil, c.cfg.refuse(ctx, c.cfg.operation(operationName(mql), mql), err)
	}
	r, err := c.submit(ctx, mql, args, submitOptions{discard: true, traced: true, subscribe: true, via: via})
	if err != nil {
		return nil, nil, err
	}
	<-r.finishedCh
	r.mu.Lock()
	sub := r.sub
	result, err := r.outcome()
	r.mu.Unlock()
	if err != nil {
		return nil, r, err
	}
	if sub == nil {
		return nil, r, errors.New("mnemic: the statement made no subscription")
	}
	sub.via = via
	_ = result
	if ctx.Err() != nil {
		sub.closeWithin(ctx)
		return nil, r, &CanceledError{Cause: context.Cause(ctx)}
	}
	return sub, r, nil
}
