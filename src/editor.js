import { Compartment, EditorState } from '@codemirror/state';
import {
  EditorView,
  crosshairCursor,
  drawSelection,
  dropCursor,
  highlightActiveLine,
  highlightActiveLineGutter,
  highlightSpecialChars,
  keymap,
  lineNumbers,
  rectangularSelection
} from '@codemirror/view';
import { defaultKeymap, history, historyKeymap, indentWithTab } from '@codemirror/commands';
import {
  StreamLanguage,
  bracketMatching,
  defaultHighlightStyle,
  foldGutter,
  foldKeymap,
  indentOnInput,
  syntaxHighlighting
} from '@codemirror/language';
import { gotoLine, highlightSelectionMatches, openSearchPanel, searchKeymap } from '@codemirror/search';
import { oneDark } from '@codemirror/theme-one-dark';
import { css } from '@codemirror/lang-css';
import { html } from '@codemirror/lang-html';
import { javascript } from '@codemirror/lang-javascript';
import { json } from '@codemirror/lang-json';
import { markdown } from '@codemirror/lang-markdown';
import { python } from '@codemirror/lang-python';
import { xml } from '@codemirror/lang-xml';
import { yaml } from '@codemirror/lang-yaml';
import { dockerFile } from '@codemirror/legacy-modes/mode/dockerfile';
import { properties } from '@codemirror/legacy-modes/mode/properties';
import { shell } from '@codemirror/legacy-modes/mode/shell';
import { toml } from '@codemirror/legacy-modes/mode/toml';

const darkThemeExtension = [
  oneDark,
  EditorView.theme(
    {
      '&': {
        backgroundColor: '#171a21',
        color: '#e8ecf5'
      },
      '.cm-gutters': {
        backgroundColor: '#13161d',
        color: '#6e7a94',
        borderRight: '1px solid #2c3344'
      },
      '.cm-activeLineGutter': {
        backgroundColor: '#1e2330'
      },
      '.cm-activeLine': {
        backgroundColor: 'rgba(79, 140, 255, 0.08)'
      }
    },
    { dark: true }
  )
];

const lightThemeExtension = [
  syntaxHighlighting(defaultHighlightStyle, { fallback: true }),
  EditorView.theme(
    {
      '&': {
        backgroundColor: '#ffffff',
        color: '#1a2030'
      },
      '.cm-gutters': {
        backgroundColor: '#f3f6fb',
        color: '#667085',
        borderRight: '1px solid #d9dfeb'
      },
      '.cm-activeLineGutter': {
        backgroundColor: '#e9effa'
      },
      '.cm-activeLine': {
        backgroundColor: 'rgba(11, 95, 255, 0.05)'
      }
    },
    { dark: false }
  )
];

function languageExtensionForPath(filePath) {
  if (!filePath) return [];

  const fileName = (filePath.split('/').pop() || '').toLowerCase();
  if (fileName === 'dockerfile' || fileName.startsWith('dockerfile.')) {
    return StreamLanguage.define(dockerFile);
  }
  if (fileName === '.bashrc' || fileName === '.zshrc' || fileName === '.profile' || fileName === '.bash_profile') {
    return StreamLanguage.define(shell);
  }

  const ext = fileName.includes('.') ? fileName.split('.').pop() : '';
  switch (ext) {
    case 'js':
    case 'mjs':
    case 'cjs':
      return javascript();
    case 'jsx':
      return javascript({ jsx: true });
    case 'ts':
      return javascript({ typescript: true });
    case 'tsx':
      return javascript({ typescript: true, jsx: true });
    case 'json':
    case 'jsonc':
      return json();
    case 'sh':
    case 'bash':
    case 'zsh':
      return StreamLanguage.define(shell);
    case 'yml':
    case 'yaml':
      return yaml();
    case 'md':
    case 'markdown':
      return markdown();
    case 'py':
      return python();
    case 'toml':
      return StreamLanguage.define(toml);
    case 'conf':
    case 'cfg':
    case 'ini':
    case 'env':
    case 'properties':
    case 'service':
    case 'timer':
    case 'socket':
      return StreamLanguage.define(properties);
    case 'xml':
    case 'svg':
      return xml();
    case 'html':
    case 'htm':
      return html();
    case 'css':
      return css();
    default:
      return [];
  }
}

export function createCodeEditor(parent, { theme = 'dark', onChange, onSave } = {}) {
  const languageCompartment = new Compartment();
  const themeCompartment = new Compartment();
  let suppressChange = false;
  let currentTheme = theme === 'light' ? 'light' : 'dark';
  let currentLangExt = [];

  const buildExtensions = () => [
    lineNumbers(),
    highlightActiveLineGutter(),
    highlightSpecialChars(),
    history(),
    foldGutter(),
    drawSelection(),
    dropCursor(),
    EditorState.allowMultipleSelections.of(true),
    indentOnInput(),
    bracketMatching(),
    rectangularSelection(),
    crosshairCursor(),
    highlightActiveLine(),
    highlightSelectionMatches(),
    keymap.of([
      {
        key: 'Mod-s',
        run: () => {
          onSave?.();
          return true;
        }
      },
      {
        key: 'Mod-h',
        run: (view) => {
          openSearchPanel(view);
          requestAnimationFrame(() => {
            view.dom.querySelector('input[name="replace"]')?.focus();
          });
          return true;
        }
      },
      {
        key: 'Mod-g',
        run: (view) => gotoLine(view)
      },
      ...defaultKeymap,
      ...searchKeymap,
      ...historyKeymap,
      ...foldKeymap,
      indentWithTab
    ]),
    EditorView.updateListener.of((update) => {
      if (update.docChanged && !suppressChange) {
        onChange?.();
      }
    }),
    languageCompartment.of(currentLangExt),
    themeCompartment.of(currentTheme === 'light' ? lightThemeExtension : darkThemeExtension)
  ];

  const view = new EditorView({
    state: EditorState.create({
      doc: '',
      extensions: buildExtensions()
    }),
    parent
  });

  return {
    getValue() {
      return view.state.doc.toString();
    },

    setValue(text, filePath = null) {
      suppressChange = true;
      if (filePath !== null) {
        currentLangExt = languageExtensionForPath(filePath);
      }
      view.setState(
        EditorState.create({
          doc: text || '',
          extensions: buildExtensions()
        })
      );
      suppressChange = false;
    },

    setLanguageFromPath(filePath) {
      currentLangExt = languageExtensionForPath(filePath);
      view.dispatch({
        effects: languageCompartment.reconfigure(currentLangExt)
      });
    },

    setTheme(nextTheme) {
      currentTheme = nextTheme === 'light' ? 'light' : 'dark';
      view.dispatch({
        effects: themeCompartment.reconfigure(
          currentTheme === 'light' ? lightThemeExtension : darkThemeExtension
        )
      });
    },

    openFind() {
      view.focus();
      openSearchPanel(view);
      requestAnimationFrame(() => {
        const input = view.dom.querySelector('input[name="search"]');
        input?.focus();
        input?.select();
      });
    },

    openReplace() {
      view.focus();
      openSearchPanel(view);
      requestAnimationFrame(() => {
        const input = view.dom.querySelector('input[name="replace"]');
        input?.focus();
        input?.select();
      });
    },

    openGoToLine() {
      view.focus();
      gotoLine(view);
    },

    focus() {
      view.focus();
    },

    layout() {
      view.requestMeasure();
    }
  };
}
