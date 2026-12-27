"""Plain/Cyrillic VT cell model adapted from pinned RC5 review test_dashboard_conpty.py with explicit live resize."""
class Screen:
    """Minimal VT cell model; unlike transcript substring checks, this handles
    ConPTY's incremental cursor-addressed redraw and avoids stale focus matches.
    Only ASCII/common Cyrillic cells are rendered by the dashboard.
    """
    def __init__(self, width=100, height=28):
        self.width, self.height = width, height
        self.rows = [[' '] * self.width for _ in range(self.height)]
        self.x, self.y = 0, 0
        self.saved = (0, 0)
        self.primary = None
        self.state, self.sequence = 'normal', ''

    def resize(self,width,height):
        def clip(rows):
            return [(row[:width]+[' ']*width)[:width] for row in rows[:height]]+[[' ']*width for _ in range(max(0,height-len(rows)))]
        self.rows=clip(self.rows)
        if self.primary is not None:
            rows,x,y=self.primary
            self.primary=(clip(rows),min(width-1,x),min(height-1,y))
        self.width,self.height=width,height
        self.x=min(width-1,self.x)
        self.y=min(height-1,self.y)

    def clear(self):
        self.rows = [[' '] * self.width for _ in range(self.height)]

    def line(self, row):
        return ''.join(self.rows[row])

    def text(self):
        return '\n'.join(''.join(row) for row in self.rows)

    def newline(self):
        if self.y < self.height - 1:
            self.y += 1
        else:
            self.rows = self.rows[1:] + [[' '] * self.width]

    def csi(self, params, final):
        try:
            nums = [int(x) if x else 0 for x in params.lstrip('?<>!').split(';')]
        except ValueError:
            return
        n = nums[0] or 1
        m = (nums[1] or 1) if len(nums) > 1 else 1
        if final in 'Hf':
            self.y, self.x = n-1, m-1
        elif final == 'A': self.y -= n
        elif final == 'B': self.y += n
        elif final == 'C': self.x += n
        elif final == 'D': self.x -= n
        elif final == 'E': self.y += n; self.x = 0
        elif final == 'F': self.y -= n; self.x = 0
        elif final in 'G`': self.x = n-1
        elif final == 'd': self.y = n-1
        elif final == 's': self.saved = (self.x, self.y)
        elif final == 'u': self.x, self.y = self.saved
        elif final == 'J':
            if nums[0] in (2, 3): self.clear()
            elif nums[0] == 0:
                self.rows[self.y][self.x:] = [' '] * (self.width-self.x)
                for row in range(self.y+1, self.height): self.rows[row] = [' '] * self.width
            elif nums[0] == 1:
                self.rows[self.y][:self.x+1] = [' '] * (self.x+1)
                for row in range(self.y): self.rows[row] = [' '] * self.width
        elif final == 'K':
            if nums[0] == 0: self.rows[self.y][self.x:] = [' '] * (self.width-self.x)
            elif nums[0] == 1: self.rows[self.y][:self.x+1] = [' '] * (self.x+1)
            elif nums[0] == 2: self.rows[self.y] = [' '] * self.width
        elif final == 'X':
            end = min(self.width, self.x+n); self.rows[self.y][self.x:end] = [' '] * (end-self.x)
        elif final == 'P':
            n = min(n,self.width-self.x); line=self.rows[self.y]
            self.rows[self.y] = line[:self.x]+line[self.x+n:]+[' ']*n
        elif final == '@':
            n = min(n,self.width-self.x); line=self.rows[self.y]
            self.rows[self.y] = line[:self.x]+[' ']*n+line[self.x:self.width-n]
        elif final in 'LM':
            n=min(n,self.height-self.y); blanks=[[' ']*self.width for _ in range(n)]
            if final=='L': self.rows=self.rows[:self.y]+blanks+self.rows[self.y:self.height-n]
            else: self.rows=self.rows[:self.y]+self.rows[self.y+n:]+blanks
        elif final in 'ST':
            n=min(n,self.height); blanks=[[' ']*self.width for _ in range(n)]
            if final=='S': self.rows=self.rows[n:]+blanks
            else: self.rows=blanks+self.rows[:self.height-n]
        elif params.startswith('?') and final in 'hl' and any(v in (47, 1047, 1049) for v in nums):
            if final == 'h' and self.primary is None:
                self.primary = (self.rows, self.x, self.y)
                self.clear(); self.x = self.y = 0
            elif final == 'l' and self.primary is not None:
                self.rows,self.x,self.y = self.primary; self.primary = None
        self.x = min(self.width-1,max(0,self.x))
        self.y = min(self.height-1,max(0,self.y))

    def feed(self, chars):
        for c in chars:
            if self.state == 'csi':
                if '@' <= c <= '~':
                    self.csi(self.sequence,c); self.state = 'normal'; self.sequence = ''
                elif c == '\x1b': self.state = 'escape'; self.sequence = ''
                else: self.sequence += c
                continue
            if self.state in ('osc','string'):
                if c == '\x07': self.state='normal'
                elif c == '\x1b': self.state='string_escape'
                continue
            if self.state == 'string_escape':
                self.state = 'normal' if c == '\\' else 'string'
                continue
            if self.state == 'charset':
                self.state='normal'; continue
            if self.state == 'escape':
                self.state = 'normal'
                if c == '[': self.state='csi'; self.sequence=''
                elif c == ']': self.state='osc'
                elif c in 'P_^X': self.state='string'
                elif c in '()*+-./': self.state='charset'
                elif c == '7': self.saved=(self.x,self.y)
                elif c == '8': self.x,self.y=self.saved
                elif c == 'D': self.newline()
                elif c == 'E': self.x=0; self.newline()
                elif c == 'M': self.y=max(0,self.y-1)
                elif c == 'c': self.clear(); self.x=self.y=0
                continue
            if c=='\x1b': self.state='escape'
            elif c=='\r': self.x=0
            elif c=='\n': self.newline()
            elif c=='\b': self.x=max(0,self.x-1)
            elif c=='\t': self.x=min(self.width-1,(self.x//8+1)*8)
            elif ord(c)>=32 and ord(c)!=127:
                self.rows[self.y][self.x]=c
                # Dashboard intentionally leaves the far-right column blank.
                self.x=min(self.width-1,self.x+1)

