package gateway

import (
	"encoding/json/v2"
	"sync"

	"github.com/itiwoja/remoru/internal/protocol"
)

// chunkEntry は貯めた chunk 1 件。
type chunkEntry struct {
	index uint64
	env   protocol.Envelope
	bytes int
}

// runChunks は実行（runId）ごとの chat.chunk / shell.chunk の貯め。
type runChunks struct {
	entries    []chunkEntry
	order      uint64 // 作った順（全体の上限を超えたら古い実行から捨てる）
	nextIndex  uint64
	totalBytes int
	truncated  bool
}

// chunkBuffers は全実行の貯め。
type chunkBuffers struct {
	mu         sync.Mutex
	runs       map[string]*runChunks
	totalBytes int
	nextOrder  uint64
}

// add は chunk を貯め、実行の中の通し番号を返す。実行ごとに maxRun を超えたら古い分から捨てて
// truncated にし、全体で maxTotal を超えたら最も古い実行の先頭から捨てる。
func (b *chunkBuffers) add(runID string, env protocol.Envelope, maxRun, maxTotal int) uint64 {
	size := len(env.Data) + len(env.Type) + 64
	if raw, err := json.Marshal(env); err == nil {
		size = len(raw)
	}
	b.mu.Lock()
	defer b.mu.Unlock()
	r := b.runs[runID]
	if r == nil {
		r = &runChunks{order: b.nextOrder}
		b.nextOrder++
		b.runs[runID] = r
	}
	index := r.nextIndex
	r.nextIndex++
	r.entries = append(r.entries, chunkEntry{index: index, env: env, bytes: size})
	r.totalBytes += size
	b.totalBytes += size
	for r.totalBytes > maxRun && len(r.entries) > 0 {
		b.dropFirst(r)
	}
	for b.totalBytes > maxTotal {
		var oldest *runChunks
		for _, x := range b.runs {
			if len(x.entries) > 0 && (oldest == nil || x.order < oldest.order) {
				oldest = x
			}
		}
		if oldest == nil {
			b.totalBytes = 0
			break
		}
		b.dropFirst(oldest)
	}
	return index
}

func (b *chunkBuffers) dropFirst(r *runChunks) {
	e := r.entries[0]
	r.entries[0] = chunkEntry{}
	r.entries = r.entries[1:]
	r.totalBytes -= e.bytes
	b.totalBytes -= e.bytes
	r.truncated = true
}

func (b *chunkBuffers) remove(runID string) {
	b.mu.Lock()
	defer b.mu.Unlock()
	if r, ok := b.runs[runID]; ok {
		b.totalBytes -= r.totalBytes
		delete(b.runs, runID)
	}
}

func (b *chunkBuffers) truncated(runID string) bool {
	b.mu.Lock()
	defer b.mu.Unlock()
	r, ok := b.runs[runID]
	return ok && r.truncated
}

// snapshot は実行ごとの貯めの写しを、作った順に返す。
func (b *chunkBuffers) snapshot() []struct {
	runID   string
	entries []chunkEntry
} {
	b.mu.Lock()
	defer b.mu.Unlock()
	out := make([]struct {
		runID   string
		entries []chunkEntry
	}, 0, len(b.runs))
	for id, r := range b.runs {
		out = append(out, struct {
			runID   string
			entries []chunkEntry
		}{id, append([]chunkEntry(nil), r.entries...)})
	}
	// 作った順に並べる（再送の順を毎回同じにする）
	for i := 1; i < len(out); i++ {
		for j := i; j > 0 && b.runs[out[j].runID].order < b.runs[out[j-1].runID].order; j-- {
			out[j], out[j-1] = out[j-1], out[j]
		}
	}
	return out
}
