import { useState } from 'react';

export default function App() {
  const [count, setCount] = useState(0);

  return (
    <main style={{ maxWidth: '40rem', margin: '4rem auto', padding: '0 1rem' }}>
      <h1>{{project_name}}</h1>
      <button type="button" onClick={() => setCount((c) => c + 1)}>
        Clicked {count} times
      </button>
      <p style={{marginTop: '1rem'}}>
        Edit <code>src/App.{{#if typescript}}tsx{{else}}jsx{{/if}}</code> and save to reload.
      </p>
    </main>
  );
}
