package protocol

// HarnessKind はハーネスの種類。Pi だけ（OpenCode・Claude Code は載せない）。
//
// 値が 1 つだけの列挙は tygo が string にしてしまうので、TS の定義は tygo.yaml の frontmatter に手で書く。
type HarnessKind string

const (
	HarnessKindPi HarnessKind = "pi"
)
