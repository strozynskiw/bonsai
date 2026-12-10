package workerpool

import (
	"reflect"
	"testing"
	"time"
)

func TestHiddenMapPreservesInputOrder(t *testing.T) {
	jobs := []int{30, 5, 20, 10, 1}
	got := Map(jobs, len(jobs), func(j int) int {
		time.Sleep(time.Duration(j) * time.Millisecond)
		return j * 10
	})
	want := []int{300, 50, 200, 100, 10}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("Map = %v, want %v (input order)", got, want)
	}
}

func TestHiddenMapLimitedWorkersStillOrdered(t *testing.T) {
	jobs := []int{20, 1, 15, 2, 10, 3}
	got := Map(jobs, 2, func(j int) int {
		time.Sleep(time.Duration(j) * time.Millisecond)
		return j
	})
	want := []int{20, 1, 15, 2, 10, 3}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("Map = %v, want %v (input order)", got, want)
	}
}
