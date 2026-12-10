package workerpool

import "testing"

func TestMapSingleWorker(t *testing.T) {
	jobs := []int{1, 2, 3, 4}
	got := Map(jobs, 1, func(j int) int { return j * 10 })
	want := []int{10, 20, 30, 40}
	if len(got) != len(want) {
		t.Fatalf("got %v, want %v", got, want)
	}
	for i := range want {
		if got[i] != want[i] {
			t.Fatalf("got %v, want %v", got, want)
		}
	}
}

func TestMapEmpty(t *testing.T) {
	got := Map(nil, 3, func(j int) int { return j })
	if len(got) != 0 {
		t.Fatalf("got %v, want empty", got)
	}
}
