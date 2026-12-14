package harness

import "testing"

func TestTextJoiner(t *testing.T) {
	var j TextJoiner
	got := j.Text("a", "読みます。") + j.Text("a", "続き") + j.Text("b", "次の段") + j.Text("b", "。")
	if want := "読みます。続き\n\n次の段。"; got != want {
		t.Fatalf("got %q, want %q", got, want)
	}
}
