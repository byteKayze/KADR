import codecs
import unittest
from screen import Screen
from kadr_winqa import private_modes, mouse_packet
class ScreenGateTests(unittest.TestCase):
    def test_fragmented_cyrillic_control_and_redraw(self):
        screen=Screen(100,28)
        decoder=codecs.getincrementaldecoder("utf-8")("strict")
        data="\x1b[?1049h\x1b[2J\x1b[7;2H  [ ] Есть права на скачивание".encode("utf-8")
        for byte in data:screen.feed(decoder.decode(bytes([byte])))
        self.assertIn("[ ] Есть права",screen.line(6))
        screen.feed("\x1b[7;5Hx")
        self.assertIn("[x] Есть права",screen.line(6))
    def test_resize_old_right_edge_is_clipped_and_new_frame_visible(self):
        screen=Screen(100,28)
        screen.feed("\x1b[4;2H"+"A"*91+"]")
        screen.resize(40,20)
        self.assertFalse(screen.line(3).rstrip().endswith("]"))
        screen.feed("\x1b[2J\x1b[4;2H"+"A"*37+"]")
        self.assertTrue(screen.line(3).rstrip().endswith("]"))
        self.assertEqual(len(screen.rows),20)
        self.assertEqual(len(screen.rows[0]),40)
    def test_mode_reset_and_mouse_packets(self):
        active=private_modes(b"\x1b[?1000;1006;1049h\x1b[?1006;1049l")
        self.assertEqual(active,{1000})
        self.assertEqual(mouse_packet(5,7,"mouse_down"),b"\x1b[<0;5;7M")
        self.assertEqual(mouse_packet(5,7,"mouse_up"),b"\x1b[<0;5;7m")
        self.assertEqual(mouse_packet(5,7,"mouse_move"),b"\x1b[<32;5;7M")
if __name__=="__main__":unittest.main()
