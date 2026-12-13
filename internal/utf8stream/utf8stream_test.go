package utf8stream

import "testing"

func TestDecoder(t *testing.T) {
	var d Decoder
	b := []byte("aあい")
	got := d.Push(b[:2]) + d.Push(b[2:5]) + d.Push(b[5:]) + d.Finish()
	if got != "aあい" {
		t.Fatal(got)
	}
	if got := d.Push([]byte{'x', 0xff, 'y'}); got != "x�y" {
		t.Fatalf("%q", got)
	}
	if got := d.Push([]byte{0xe3, 0x81}) + d.Finish(); got != "�" {
		t.Fatalf("%q", got)
	}
	if got := d.Finish(); got != "" {
		t.Fatalf("%q", got)
	}
}
