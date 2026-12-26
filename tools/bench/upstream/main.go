package main
import ("io";"net/http";"strings")
func main(){
 body:=strings.Repeat("x",1024)
 http.HandleFunc("/",func(w http.ResponseWriter,r *http.Request){ io.Copy(io.Discard,r.Body); w.Write([]byte(body)) })
 http.ListenAndServe("127.0.0.1:20000",nil)
}
