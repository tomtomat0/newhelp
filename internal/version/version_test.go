package version

import "testing"

func TestParse(t *testing.T) {
	v, err := Parse("1.4.0")
	if err != nil || v != (V{1, 4, 0}) {
		t.Fatalf("Parse(1.4.0) = %+v, %v", v, err)
	}
	if v.String() != "1.4.0" {
		t.Fatalf("String() = %q", v.String())
	}
	if v, err := Parse("99999.0.12"); err != nil || v != (V{99999, 0, 12}) {
		t.Fatalf("Parse(99999.0.12) = %+v, %v", v, err)
	}
	for _, s := range []string{"", "1.4", "v1.4.0", "1.4.0-rc1", "-1.0.0", "100000.0.0", "1.4.0.0", "1..0", "1.4.x", "+1.4.0", " 1.4.0", "1.4.0\n", "1.٤.0"} {
		if v, err := Parse(s); err == nil {
			t.Errorf("Parse(%q) = %+v, want an error", s, v)
		}
	}
}

func TestLess(t *testing.T) {
	cases := []struct {
		a, b string
		less bool
	}{
		{"1.4.0", "1.10.0", true},
		{"1.10.0", "1.4.0", false},
		{"1.4.0", "1.4.0", false},
		{"1.4.0", "1.4.1", true},
		{"1.9.9", "2.0.0", true},
		{"2.0.0", "1.99.99", false},
	}
	for _, c := range cases {
		a, _ := Parse(c.a)
		b, _ := Parse(c.b)
		if got := a.Less(b); got != c.less {
			t.Errorf("%s.Less(%s) = %v, want %v", c.a, c.b, got, c.less)
		}
	}
}

func TestCurrent(t *testing.T) {
	saved := Version
	t.Cleanup(func() { Version = saved })
	Version = "1.4.2"
	if got := Current(); got != (V{1, 4, 2}) {
		t.Fatalf("Current() = %+v", got)
	}
	Version = "dev"
	if got := Current(); got != (V{}) {
		t.Fatalf("Current() with an invalid Version = %+v, want 0.0.0", got)
	}
}
