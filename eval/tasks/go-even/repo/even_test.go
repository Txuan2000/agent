package even

import "testing"

func TestIsEven(t *testing.T) {
	for n, want := range map[int]bool{0: true, 1: false, 2: true, 7: false, -4: true, -3: false} {
		if got := IsEven(n); got != want {
			t.Errorf("IsEven(%d) = %v, want %v", n, got, want)
		}
	}
}
